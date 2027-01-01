//! The elevated steps of `upgrade` behind one rights prompt that comes before the wait for the jobs.
//! `upgrade` starts this binary once more with administrator rights right after the user agreed; that
//! process, the helper, waits and runs a step when it is told to. What it may do is fixed by its
//! command line, which the user approved. The directory of signals belongs to the user, so nothing in
//! it is read: a file there only says "now" for one of the steps, or "leave". The helper leaves
//! without a change when it is told to, when the directory is gone, when the `upgrade` that started it
//! no longer runs, and when the new binary is not the one it was started for. It answers over its
//! standard output.

use super::down_cmd::{
    finish_within, COPIES_STOPPED_WITHIN, SERVICES_WITHIN, SERVICE_UPDATE_WITHIN,
};
use super::upgrade_copies::{Binaries, Finished, ForUser, Found};
use super::upgrade_hooks::Registrations;
use crate::config_edit::{ElevatedOutput, Elevator, NotElevated};
use crate::os_service::{Os, OsSystem};
use async_trait::async_trait;
use lr_abstractions::{Clock, Liveness, ProcessInspector};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

/// How often the helper looks for a signal.
pub const LOOK_EVERY: Duration = Duration::from_millis(200);

const CLOSED_WITHIN: Duration = Duration::from_secs(10);
const DIR_PREFIX: &str = "upgrade-helper-";
const ABORT: &str = "abort";
const SKIP_PREFIX: &str = "skip-runner-";
const MARK: &str = "@localrunner-helper ";

/// A step the helper runs when it is told to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// The update of the broker service.
    Broker,
    /// The start of the runner services.
    Runners,
    /// The update of the binaries of other OS users.
    Copies,
}

impl Phase {
    /// The name of the file that starts this step.
    pub fn signal(self) -> &'static str {
        match self {
            Phase::Broker => "go-broker",
            Phase::Runners => "go-runners",
            Phase::Copies => "go-copies",
        }
    }

    /// How long `upgrade` waits for the end of this step.
    pub fn within(self) -> Duration {
        match self {
            Phase::Broker => SERVICES_WITHIN + SERVICE_UPDATE_WITHIN,
            Phase::Runners => SERVICES_WITHIN,
            Phase::Copies => SERVICES_WITHIN + 3 * COPIES_STOPPED_WITHIN,
        }
    }
}

/// The update of the binaries of other OS users, as the user agreed to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiesStep {
    /// The uid of the user who runs `upgrade`.
    pub user: u32,
    /// The binary of this installation.
    pub installed: PathBuf,
    /// What `upgrade` found and showed.
    pub found: Found,
}

/// Everything the helper may do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Steps {
    /// Update the broker service.
    pub broker: bool,
    /// Start the services of these runners.
    pub runners: Vec<String>,
    /// Update the binaries of other OS users.
    pub copies: Option<CopiesStep>,
}

impl Steps {
    fn phases(&self) -> Vec<Phase> {
        [
            (self.broker, Phase::Broker),
            (!self.runners.is_empty(), Phase::Runners),
            (self.copies.is_some(), Phase::Copies),
        ]
        .into_iter()
        .filter_map(|(wanted, phase)| wanted.then_some(phase))
        .collect()
    }
}

/// The arguments of the hidden command `upgrade-helper`.
#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
pub struct HelperArgs {
    /// The pid of the `upgrade` that started the helper.
    #[arg(long, require_equals = true)]
    pub parent: u32,
    /// The start fingerprint of that process.
    #[arg(long, require_equals = true)]
    pub parent_start: u64,
    /// The SHA-256 of the new binary.
    #[arg(long, require_equals = true)]
    pub sha256: String,
    /// The directory of the signals.
    #[arg(long, require_equals = true)]
    pub signals: PathBuf,
    /// What the helper may do, as JSON.
    #[arg(long, require_equals = true)]
    pub steps: String,
}

impl HelperArgs {
    /// The command line after the program.
    pub fn argv(&self) -> Vec<String> {
        vec![
            "upgrade-helper".into(),
            format!("--parent={}", self.parent),
            format!("--parent-start={}", self.parent_start),
            format!("--sha256={}", self.sha256),
            format!("--signals={}", self.signals.display()),
            format!("--steps={}", self.steps),
        ]
    }

    /// The steps, refused when they name a runner by something that is no runner name.
    pub fn steps(&self) -> Result<Steps, String> {
        let steps: Steps =
            serde_json::from_str(&self.steps).map_err(|e| format!("--steps: {e}"))?;
        for name in &steps.runners {
            crate::runner_config::check_runner_name(name)?;
        }
        Ok(steps)
    }
}

/// The directory through which `upgrade` tells the helper to go on or to leave.
#[derive(Debug, Clone)]
pub struct Signals {
    dir: PathBuf,
}

impl Signals {
    /// Makes a directory of signals in the state directory `root` and removes what an `upgrade` that
    /// was killed left there.
    pub fn open(root: &Path, clock: &dyn Clock) -> Result<Signals, String> {
        let shown = |e: std::io::Error| format!("{}: {e}", root.display());
        let root = std::path::absolute(root).map_err(shown)?;
        for old in std::fs::read_dir(&root).map_err(shown)?.flatten() {
            if old.file_name().to_string_lossy().starts_with(DIR_PREFIX) {
                let _ = std::fs::remove_dir_all(old.path());
            }
        }
        let name = format!("{DIR_PREFIX}{}-{}", std::process::id(), clock.now().0);
        let dir = root.join(name);
        std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Signals { dir })
    }

    /// The signals in `dir`, as the helper sees them.
    pub fn at(dir: PathBuf) -> Signals {
        Signals { dir }
    }

    /// The directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Tells the helper to run `phase`.
    pub fn go(&self, phase: Phase) -> Result<(), String> {
        self.put(phase.signal())
            .map_err(|e| format!("{}: {e}", self.dir.display()))
    }

    /// Tells the helper to leave the service of runner `name` as it is; it only narrows what the
    /// helper was started for.
    pub fn skip(&self, name: &str) -> Result<(), String> {
        self.put(&format!("{SKIP_PREFIX}{name}"))
            .map_err(|e| format!("{}: {e}", self.dir.display()))
    }

    /// Tells the helper to leave, for good.
    pub fn abort(&self) {
        let _ = self.put(ABORT);
        let _ = std::fs::remove_dir_all(&self.dir);
    }

    fn put(&self, name: &str) -> std::io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.dir.join(name))
            .map(|_| ())
    }

    fn told(&self, phase: Phase) -> bool {
        std::fs::symlink_metadata(self.dir.join(phase.signal())).is_ok()
    }

    fn skipped(&self, name: &str) -> bool {
        std::fs::symlink_metadata(self.dir.join(format!("{SKIP_PREFIX}{name}"))).is_ok()
    }

    fn aborted(&self) -> bool {
        let here = std::fs::symlink_metadata(&self.dir).is_ok_and(|m| m.is_dir());
        let quiet = std::fs::symlink_metadata(self.dir.join(ABORT))
            .is_err_and(|e| e.kind() == ErrorKind::NotFound);
        !(here && quiet)
    }
}

/// What the helper says to `upgrade`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Message {
    /// It has the rights and waits.
    Ready,
    /// It begins this step.
    Began(Phase),
    /// This step has ended.
    Done {
        /// The step.
        phase: Phase,
        /// Why it failed.
        failed: Option<String>,
        /// What [`Phase::Copies`] did.
        copies: Option<Finished>,
    },
}

/// Writes `message` as a line of the output of the helper; whoever reads it may be gone.
pub fn tell(out: &mut dyn Write, message: &Message) {
    if let Ok(text) = serde_json::to_string(message) {
        let _ = out.write_all(format!("{MARK}{text}\n").as_bytes());
        let _ = out.flush();
    }
}

/// The steps as the helper carries them out.
#[async_trait]
pub trait Work: Send + Sync {
    /// An error when the new binary is no longer the one the helper was started for.
    fn unchanged(&self) -> Result<(), String>;
    /// Updates the broker service.
    async fn broker(&self) -> Result<(), String>;
    /// Starts the services of `names`.
    async fn runners(&self, names: &[String]) -> Result<(), String>;
    /// Updates the binaries of other OS users.
    async fn copies(&self, step: &CopiesStep) -> Finished;
}

/// The helper: runs each of `steps` once, when its signal is there, until all have run; the exit code
/// is 1 when it left before that.
pub async fn serve(
    steps: &Steps,
    signals: &Signals,
    parent_lives: &(dyn Fn() -> bool + Sync),
    work: &dyn Work,
    clock: &dyn Clock,
    out: &mut (dyn Write + Send),
) -> i32 {
    let mut left = steps.phases();
    if signals.aborted() || !parent_lives() {
        return 1;
    }
    tell(out, &Message::Ready);
    while !left.is_empty() {
        let next = left.iter().position(|phase| signals.told(*phase));
        if signals.aborted() || !parent_lives() {
            return 1;
        }
        let Some(next) = next else {
            clock.sleep(LOOK_EVERY).await;
            continue;
        };
        let phase = left.remove(next);
        let mut copies = None;
        let done = match work.unchanged() {
            Err(why) => Err(why),
            Ok(()) if signals.aborted() || !parent_lives() => return 1,
            Ok(()) => {
                tell(out, &Message::Began(phase));
                match (phase, &steps.copies) {
                    (Phase::Broker, _) => work.broker().await,
                    (Phase::Runners, _) => {
                        let wanted: Vec<String> = steps
                            .runners
                            .iter()
                            .filter(|name| !signals.skipped(name))
                            .cloned()
                            .collect();
                        work.runners(&wanted).await
                    }
                    (Phase::Copies, Some(step)) => {
                        copies = Some(work.copies(step).await);
                        Ok(())
                    }
                    (Phase::Copies, None) => Ok(()),
                }
            }
        };
        tell(
            out,
            &Message::Done {
                phase,
                failed: done.err(),
                copies,
            },
        );
    }
    0
}

/// The SHA-256 of the file `path` in hex.
pub fn sha256_of(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map(|bytes| hex(&bytes))
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The new binary, kept as it was when the helper started: on Windows the file is held open so that
/// nobody can write, rename or delete it; elsewhere a copy lies in a directory only root can write.
#[derive(Debug)]
pub struct Pinned {
    given: PathBuf,
    sha256: String,
    kept: PathBuf,
    #[cfg(windows)]
    _held: std::fs::File,
    #[cfg(not(windows))]
    dir: PathBuf,
}

impl Pinned {
    /// Pins the file `exe`; an error when its SHA-256 is not `sha256`.
    pub fn take(exe: &Path, sha256: &str) -> Result<Pinned, String> {
        let shown = |e: std::io::Error| format!("{}: {e}", exe.display());
        #[cfg(windows)]
        {
            use std::io::Read;
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_SHARE_READ: u32 = 1;
            let mut held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(exe)
                .map_err(shown)?;
            let mut bytes = Vec::new();
            held.read_to_end(&mut bytes).map_err(shown)?;
            same(exe, &bytes, sha256)?;
            Ok(Pinned {
                given: exe.to_path_buf(),
                sha256: sha256.to_string(),
                kept: exe.to_path_buf(),
                _held: held,
            })
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
            let bytes = std::fs::read(exe).map_err(shown)?;
            same(exe, &bytes, sha256)?;
            let mut random = [0u8; 16];
            getrandom::getrandom(&mut random).map_err(|e| format!("no random bytes: {e}"))?;
            let name: String = random.iter().map(|b| format!("{b:02x}")).collect();
            let dir = Path::new("/tmp").join(format!("al-localrunner-{name}"));
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|e| format!("{}: {e}", dir.display()))?;
            let pinned = Pinned {
                given: exe.to_path_buf(),
                sha256: sha256.to_string(),
                kept: dir.join("localrunner"),
                dir,
            };
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(&pinned.kept)
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(|e| format!("{}: {e}", pinned.kept.display()))?;
            Ok(pinned)
        }
    }

    /// The file to install from.
    pub fn path(&self) -> &Path {
        &self.kept
    }

    /// An error when the file given to [`Pinned::take`] is no longer the same.
    pub fn unchanged(&self) -> Result<(), String> {
        let shown = |e: std::io::Error| format!("{}: {e}", self.given.display());
        let bytes = std::fs::read(&self.given).map_err(shown)?;
        same(&self.given, &bytes, &self.sha256)
    }
}

#[cfg(not(windows))]
impl Drop for Pinned {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn same(path: &Path, bytes: &[u8], sha256: &str) -> Result<(), String> {
    match hex(bytes) == sha256 {
        true => Ok(()),
        false => Err(format!(
            "{} is not the file the rights were given for: nothing was changed",
            path.display()
        )),
    }
}

struct OsWork {
    binary: Pinned,
}

#[async_trait]
impl Work for OsWork {
    fn unchanged(&self) -> Result<(), String> {
        self.binary.unchanged()
    }

    async fn broker(&self) -> Result<(), String> {
        match super::service_cmd::update_service_from(self.binary.path())? {
            0 => Ok(()),
            code => Err(format!("`broker update-service` ended with code {code}")),
        }
    }

    async fn runners(&self, names: &[String]) -> Result<(), String> {
        let say = |line: &str| {
            let _ = writeln!(std::io::stdout(), "{line}");
        };
        match super::service_cmd::restart_runner_services_on(&OsSystem, Os::current(), names, &say)
        {
            0 => Ok(()),
            _ => Err("not every service was started".into()),
        }
    }

    async fn copies(&self, step: &CopiesStep) -> Finished {
        let source = self.binary.path().to_path_buf();
        let machine = ForUser::new(step.user, source.clone());
        let binaries = Binaries {
            installed: step.installed.clone(),
            source,
            old: None,
            new: env!("CARGO_PKG_VERSION").into(),
        };
        let now = step.found.registrations.clone();
        let stop = machine.clone();
        finish_within(machine, move || stop.stop(), &binaries, &step.found, now).await
    }
}

/// `upgrade-helper`: the helper on this machine. A process without administrator rights is refused.
pub async fn run(args: &HelperArgs, elevated: bool) -> Result<i32, String> {
    if !elevated {
        return Err(
            "upgrade-helper is started by `localrunner upgrade` with administrator rights".into(),
        );
    }
    let steps = args.steps()?;
    if !args.signals.is_absolute() {
        return Err("--signals: not an absolute path".into());
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    let work = OsWork {
        binary: Pinned::take(&exe, &args.sha256)?,
    };
    tokio::spawn(async { while tokio::signal::ctrl_c().await.is_ok() {} });
    let (pid, start) = (args.parent, args.parent_start);
    let parent_lives = move || lr_exec::OsProcessInspector.liveness(pid, start) == Liveness::Alive;
    Ok(serve(
        &steps,
        &Signals::at(args.signals.clone()),
        &parent_lives,
        &work,
        &lr_exec::SystemClock,
        &mut std::io::stdout(),
    )
    .await)
}

enum Heard {
    Said(Message),
    Ended(Result<i32, NotElevated>),
}

/// Takes the messages of the helper out of its output and passes the rest on, line by line.
struct Lines {
    heard: UnboundedSender<Heard>,
    rest: Box<dyn Write + Send>,
    line: Vec<u8>,
}

impl Lines {
    fn pass(&mut self) -> std::io::Result<()> {
        let line = std::mem::take(&mut self.line);
        let message = std::str::from_utf8(&line)
            .ok()
            .and_then(|text| text.trim_end().strip_prefix(MARK))
            .and_then(|text| serde_json::from_str(text).ok());
        match message {
            Some(message) => {
                let _ = self.heard.send(Heard::Said(message));
                Ok(())
            }
            None => self.rest.write_all(&line),
        }
    }
}

impl Write for Lines {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for piece in buf.split_inclusive(|b| *b == b'\n') {
            self.line.extend_from_slice(piece);
            if piece.ends_with(b"\n") {
                self.pass()?;
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.rest.flush()
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        if !self.line.is_empty() {
            let _ = self.pass();
        }
        let _ = self.rest.flush();
    }
}

/// The running helper, as `upgrade` holds it. Dropped, it tells the helper to leave.
pub struct Helper {
    signals: Signals,
    heard: UnboundedReceiver<Heard>,
    clock: Arc<dyn Clock>,
    ended: Option<String>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        self.signals.abort();
    }
}

fn how(ended: Result<i32, NotElevated>) -> String {
    match ended {
        Ok(code) => format!("exit code {code}"),
        Err(NotElevated::Refused(why) | NotElevated::Unavailable(why)) => why,
    }
}

/// Starts the helper for `steps` from the binary `exe` through `elevator`, which shows the one rights
/// prompt, and waits until it is ready. `None` when this session cannot ask for a helper (no terminal
/// for `sudo`, or its directory cannot be made): each step then asks for its rights itself. An error
/// is a refused or unanswered prompt; the helper then never runs a step.
pub async fn start(
    elevator: Arc<dyn Elevator + Send + Sync>,
    clock: Arc<dyn Clock>,
    root: &Path,
    exe: &Path,
    steps: &Steps,
) -> Result<Option<Helper>, String> {
    let parent = std::process::id();
    let prepared = (
        lr_exec::process_start(parent),
        sha256_of(exe),
        serde_json::to_string(steps),
        Signals::open(root, clock.as_ref()),
    );
    let (Some(parent_start), Ok(sha256), Ok(steps), Ok(signals)) = prepared else {
        return Ok(None);
    };
    let args = HelperArgs {
        parent,
        parent_start,
        sha256,
        signals: signals.dir().to_path_buf(),
        steps,
    };
    let (tx, heard) = unbounded_channel();
    let output = ElevatedOutput {
        out: Box::new(Lines {
            heard: tx.clone(),
            rest: Box::new(super::slow::stdout()),
            line: Vec::new(),
        }),
        err: Box::new(super::slow::stderr()),
    };
    let (exe, argv) = (exe.to_path_buf(), args.argv());
    let _quiet = cfg!(unix).then(super::slow::pause);
    std::thread::spawn(move || {
        let ended = elevator.run_elevated_to(&exe, &argv, output);
        let _ = tx.send(Heard::Ended(ended));
    });
    let mut helper = Helper {
        signals,
        heard,
        clock: clock.clone(),
        ended: None,
    };
    let mut limit = clock.sleep(SERVICES_WITHIN);
    loop {
        let heard = tokio::select! {
            biased;
            heard = helper.heard.recv() => heard,
            _ = &mut limit => {
                return Err(format!(
                    "no answer within {} s from the rights prompt; a prompt answered now changes nothing",
                    SERVICES_WITHIN.as_secs()
                ));
            }
        };
        match heard {
            Some(Heard::Said(Message::Ready)) => return Ok(Some(helper)),
            Some(Heard::Said(_)) => {}
            Some(Heard::Ended(Err(NotElevated::Unavailable(_)))) => return Ok(None),
            Some(Heard::Ended(Err(NotElevated::Refused(why)))) => return Err(why),
            Some(Heard::Ended(Ok(code))) => {
                return Err(format!(
                    "the process that was to get the rights ended with code {code}"
                ));
            }
            None => return Err("the process that was to get the rights is gone".into()),
        }
    }
}

impl Helper {
    /// Leaves the services of `names` out of [`Phase::Runners`].
    pub fn skip_runners(&self, names: &[String]) -> Result<(), String> {
        names.iter().try_for_each(|name| self.signals.skip(name))
    }

    /// Tells the helper to run `phase` and waits for its end; what it did to the binaries of other OS
    /// users is the value, why the step failed the error.
    pub async fn run(&mut self, phase: Phase) -> Result<Option<Finished>, String> {
        if let Some(how) = &self.ended {
            return Err(gone(how));
        }
        self.signals.go(phase)?;
        let mut limit = self.clock.sleep(phase.within());
        let mut began = false;
        loop {
            let heard = tokio::select! {
                biased;
                heard = self.heard.recv() => heard,
                _ = &mut limit => {
                    self.signals.abort();
                    self.ended = Some("it was told to leave".into());
                    let seconds = phase.within().as_secs();
                    return Err(match began {
                        true => format!("it began and did not finish within {seconds} s: it may still run; check `localrunner doctor`"),
                        false => format!("it did not begin within {seconds} s"),
                    });
                }
            };
            match heard {
                Some(Heard::Said(Message::Began(p))) => began |= p == phase,
                Some(Heard::Said(Message::Done {
                    phase: p,
                    failed,
                    copies,
                })) if p == phase => return failed.map_or(Ok(copies), Err),
                Some(Heard::Said(_)) => {}
                Some(Heard::Ended(ended)) => {
                    let how = how(ended);
                    let why = gone(&how);
                    self.ended = Some(how);
                    return Err(why);
                }
                None => return Err(gone("no exit code")),
            }
        }
    }

    /// [`Phase::Copies`]: `now` are the registrations known after the roles are back. Those the helper
    /// was not started for are only looked at and named, without any rights, by `look`.
    pub async fn copies<F, Fut>(&mut self, now: Registrations, look: F) -> Finished
    where
        F: FnOnce(Registrations) -> Fut,
        Fut: std::future::Future<Output = Finished>,
    {
        let mut done = match self.run(Phase::Copies).await {
            Ok(Some(done)) => done,
            failed => {
                let why = failed.err().unwrap_or_else(|| "it gave no result".into());
                let mut left = look(now).await;
                left.left = true;
                left.lines.insert(
                    0,
                    (
                        crate::render::Level::Warn,
                        format!("other localrunner binaries: not updated: {why}"),
                    ),
                );
                return left;
            }
        };
        let (Registrations::Known(now), Registrations::Known(seen)) = (now, &done.all) else {
            return done;
        };
        let new: Vec<_> = now.iter().filter(|r| !seen.contains(r)).cloned().collect();
        if new.is_empty() {
            return done;
        }
        let more = look(Registrations::Known(new)).await;
        done.lines.extend(more.lines);
        done.left |= more.left;
        done.unchecked |= more.unchecked;
        if let (Registrations::Known(own), Registrations::Known(more)) =
            (&mut done.registrations, more.registrations)
        {
            own.extend(more);
        }
        done.all = Registrations::Known(now);
        done
    }

    /// Tells the helper to leave and waits a moment until it has: its binary lies in a folder that is
    /// removed after `upgrade`.
    pub async fn close(mut self) {
        self.signals.abort();
        if self.ended.is_some() {
            return;
        }
        let mut limit = self.clock.sleep(CLOSED_WITHIN);
        loop {
            tokio::select! {
                biased;
                heard = self.heard.recv() => match heard {
                    Some(Heard::Said(_)) => {}
                    Some(Heard::Ended(_)) | None => return,
                },
                _ = &mut limit => return,
            }
        }
    }
}

fn gone(how: &str) -> String {
    format!("the process with the administrator rights has ended ({how})")
}
