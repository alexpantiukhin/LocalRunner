//! Commands that need administrator rights ask for them themselves: an ordinary terminal is
//! enough. Only the step that needs the rights runs elevated (the UAC prompt on Windows,
//! `sudo` elsewhere), as a re-run of that one command, and its output and exit code come back
//! to the terminal the user typed in. Nothing is elevated without an interactive terminal,
//! without a yes at the question, or with `--no-elevate`.

use super::confirm::{confirm, Console, Stdio, Strength};
use crate::config_edit::{elevated_command_line_as, rerun_elevated_as, Elevator, OsElevator};
use crate::os_service::{service_account, service_binary, Os};
use crate::paths::Layout;
use std::io::Write;
use std::path::{Path, PathBuf};

/// What is done with the rights and why they are needed, as the question says it.
#[derive(Debug, Clone, Copy)]
pub struct Need<'a> {
    /// The command, for example `broker update-service`.
    pub what: &'a str,
    /// What the step does with the rights.
    pub why: &'a str,
}

/// The state of the process that wants the rights.
#[derive(Debug, Clone, Copy)]
pub struct Session {
    /// This process already has them.
    pub elevated: bool,
    /// This process is the elevated re-run of a command and must not elevate again.
    pub child: bool,
    /// `--dry-run`: nothing is changed, so nothing is elevated.
    pub dry_run: bool,
    /// `--no-elevate`: never ask for rights.
    pub no_elevate: bool,
}

/// What `ask_for_rights` decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Run the step in this process: it has the rights, or nothing is changed.
    Here,
    /// The step ran elevated; this is its exit code.
    Elevated(i32),
    /// The user did not agree.
    Declined,
}

/// The session of this process.
pub fn session(dry_run: bool, no_elevate: bool, child: bool) -> Session {
    Session {
        elevated: crate::host::is_elevated(),
        child,
        dry_run,
        no_elevate,
    }
}

/// The global flags that point a re-run at this installation, before the subcommand.
pub fn layout_args(layout: &Layout) -> Vec<String> {
    vec![
        "--state-dir".into(),
        layout.root.display().to_string(),
        "--config-dir".into(),
        layout.config.display().to_string(),
    ]
}

/// The command line of an elevated `doctor` for this installation, after the program.
pub fn doctor_args(layout: &Layout, json: bool) -> Vec<String> {
    let mut args = layout_args(layout);
    args.push("doctor".into());
    if json {
        args.push("--json".into());
    }
    args
}

/// Decides how the step runs. Without the rights, with a terminal and without `--no-elevate`
/// it says what will be done with them, asks, and on a yes runs `args` (the whole command
/// line after the program) elevated through `elevator`. Without a terminal, or with
/// `--no-elevate`, it is an error that names the command to run by hand. A prompt the user
/// refuses is reported by `elevator` on `err` with the command to run by hand.
#[allow(clippy::too_many_arguments)]
pub fn ask_for_rights(
    need: &Need<'_>,
    session: &Session,
    args: &[String],
    console: &mut Console<'_>,
    elevator: &dyn Elevator,
    os: Os,
    exe: &Path,
    err: &mut dyn Write,
) -> Result<Outcome, String> {
    ask_for_rights_as(need, session, args, console, elevator, os, exe, None, err)
}

/// The binary and the OS user that run an admin command of a broker that is an OS service on
/// Unix: the service's own copy of the binary, as the service's account, because its admin
/// channel is open only to that account and to root. `None` when the broker is no service or
/// the OS is Windows, where an administrator opens the channel.
pub fn broker_admin_target(os: Os, service: bool) -> Option<(PathBuf, &'static str)> {
    (service && os != Os::Windows).then(|| (service_binary(os), service_account(os)))
}

/// [`ask_for_rights`] that runs the step as the OS user `user` (`sudo -u user`) where it is
/// given, instead of as an administrator.
#[allow(clippy::too_many_arguments)]
pub fn ask_for_rights_as(
    need: &Need<'_>,
    session: &Session,
    args: &[String],
    console: &mut Console<'_>,
    elevator: &dyn Elevator,
    os: Os,
    exe: &Path,
    user: Option<&str>,
    err: &mut dyn Write,
) -> Result<Outcome, String> {
    ask_for_rights_consent(
        need, session, args, console, elevator, os, exe, user, false, err,
    )
}

/// [`ask_for_rights_as`] where `yes` says the user has already agreed (`--yes` of the command
/// that needs the rights): the question is not asked, so nothing waits for an answer.
#[allow(clippy::too_many_arguments)]
pub fn ask_for_rights_consent(
    need: &Need<'_>,
    session: &Session,
    args: &[String],
    console: &mut Console<'_>,
    elevator: &dyn Elevator,
    os: Os,
    exe: &Path,
    user: Option<&str>,
    yes: bool,
    err: &mut dyn Write,
) -> Result<Outcome, String> {
    if session.dry_run || session.elevated || session.child {
        return Ok(Outcome::Here);
    }
    if session.no_elevate || (!console.terminal && !yes) {
        return Err(format!(
            "{} needs administrator rights; run: {}",
            need.what,
            elevated_command_line_as(os, exe, args, user)
        ));
    }
    let _ = writeln!(
        console.out,
        "{} needs administrator rights: {}",
        need.what, need.why
    );
    let question = format!("ask for them now ({})?", prompt(os));
    if !confirm(need.what, &question, Strength::Normal, yes, console)? {
        let _ = writeln!(
            console.out,
            "not run: administrator rights were not granted"
        );
        return Ok(Outcome::Declined);
    }
    Ok(Outcome::Elevated(rerun_elevated_as(
        elevator, os, exe, args, user, err,
    )))
}

/// A command that failed because the OS refused it the admin channel of the broker: with a
/// terminal it asks for the rights and runs `args` elevated, and the exit code is the re-run's.
/// Any other failure, or no terminal, `--no-elevate`, or a no, keeps the original result.
pub fn retry_if_denied(
    result: Result<i32, String>,
    need: &Need<'_>,
    session: &Session,
    args: &[String],
) -> Result<i32, String> {
    let denied = matches!(&result, Err(e)
        if e.starts_with("the broker admin channel is not reachable") && super::admin_cmd::access_denied(e));
    if !denied {
        return result;
    }
    match offer(need, session, args) {
        Some(code) => Ok(code),
        None => result,
    }
}

/// [`retry_if_denied`] for a command of the broker's admin channel; `tail` is the command line
/// after the program, without the flags that point at an installation. A broker that is an OS
/// service on Unix is reached as its own account with its own binary
/// (`sudo -u al-localrunner /usr/local/libexec/al-localrunner/localrunner ...`), which is also
/// the line printed when there is no terminal or with `--no-elevate`; any other broker is
/// reached by the administrator rights of [`retry_if_denied`].
pub fn retry_as_broker(
    result: Result<i32, String>,
    need: &Need<'_>,
    session: &Session,
    layout: &Layout,
    tail: &[String],
) -> Result<i32, String> {
    let denied = matches!(&result, Err(e)
        if e.starts_with("the broker admin channel is not reachable") && super::admin_cmd::access_denied(e));
    if !denied {
        return result;
    }
    let Some((exe, user)) = broker_admin_target(Os::current(), layout.broker_is_service()) else {
        let mut args = layout_args(layout);
        args.extend(tail.iter().cloned());
        return retry_if_denied(result, need, session, &args);
    };
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    let mut err = super::slow::stderr();
    match ask_for_rights_as(
        need,
        session,
        tail,
        &mut console,
        &OsElevator,
        Os::current(),
        &exe,
        Some(user),
        &mut err,
    ) {
        Ok(Outcome::Elevated(code)) => Ok(code),
        Ok(_) => result,
        Err(line) => result.map_err(|e| format!("{e}\n{line}")),
    }
}

fn this_binary() -> Result<std::path::PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))
}

/// Asks once, ahead of all of `needs`, whether they may run with administrator rights, so
/// nothing but the OS prompt is left for the steps themselves: `false` without steps and with
/// `--no-elevate`, which leaves them to the user also in a process that has the rights; `true`
/// when the process has them or `yes` answers; `false` on a no or without a terminal to ask on.
pub fn agree(
    needs: &[Need<'_>],
    session: &Session,
    os: Os,
    yes: bool,
    console: &mut Console<'_>,
) -> bool {
    let Some(first) = needs.first() else {
        return false;
    };
    if session.no_elevate {
        return false;
    }
    if yes || session.elevated || session.child {
        return true;
    }
    if !console.terminal {
        return false;
    }
    for need in needs {
        let _ = writeln!(
            console.out,
            "{} needs administrator rights: {}",
            need.what, need.why
        );
    }
    let question = format!("ask for them now ({})?", prompt(os));
    confirm(first.what, &question, Strength::Normal, yes, console).unwrap_or(false)
}

/// Whether a step of `session` gets its rights from a prompt of the OS.
pub fn asks_the_os(session: &Session) -> bool {
    !(session.elevated || session.child || session.dry_run || session.no_elevate)
}

fn prompt(os: Os) -> &'static str {
    match os {
        Os::Windows => "a UAC prompt",
        _ => "sudo",
    }
}

/// Runs `run` in this process when it can, otherwise as the elevated re-run of `args`; the
/// exit code is the step's. A user who says no gets exit code 1.
pub fn run_with_rights(
    need: &Need<'_>,
    session: &Session,
    args: &[String],
    run: impl FnOnce() -> Result<i32, String>,
) -> Result<i32, String> {
    run_with_rights_consent(need, session, args, false, run)
}

/// [`run_with_rights`] where `yes` says the user has already agreed: nothing is asked but the
/// rights themselves by the OS.
pub fn run_with_rights_consent(
    need: &Need<'_>,
    session: &Session,
    args: &[String],
    yes: bool,
    run: impl FnOnce() -> Result<i32, String>,
) -> Result<i32, String> {
    run_with_rights_from(&this_binary()?, need, session, args, yes, run)
}

/// [`run_with_rights_consent`] that re-runs, and names in the line to run by hand, the binary
/// `exe` instead of this one: `upgrade` runs from a temporary folder that is removed after it.
pub fn run_with_rights_from(
    exe: &Path,
    need: &Need<'_>,
    session: &Session,
    args: &[String],
    yes: bool,
    run: impl FnOnce() -> Result<i32, String>,
) -> Result<i32, String> {
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    let mut err = super::slow::stderr();
    let outcome = ask_for_rights_consent(
        need,
        session,
        args,
        &mut console,
        &OsElevator,
        Os::current(),
        exe,
        None,
        yes,
        &mut err,
    )?;
    match outcome {
        Outcome::Here => run(),
        Outcome::Elevated(code) => Ok(code),
        Outcome::Declined => Ok(1),
    }
}

/// Offers a step that the command left for an administrator: with a terminal it asks and runs
/// `args` elevated and returns its exit code; without one, with `--no-elevate` or on a no
/// it returns `None` and the command keeps the hint it already printed.
pub fn offer(need: &Need<'_>, session: &Session, args: &[String]) -> Option<i32> {
    let exe = this_binary().ok()?;
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    let mut err = super::slow::stderr();
    match ask_for_rights(
        need,
        session,
        args,
        &mut console,
        &OsElevator,
        Os::current(),
        &exe,
        &mut err,
    ) {
        Ok(Outcome::Elevated(code)) => Some(code),
        _ => None,
    }
}
