//! Autostart of a hub or runner at the user's logon (spec 3.12, 10): a Task Scheduler task on
//! Windows, a systemd user unit on Linux, a LaunchAgent on macOS; always under the user who
//! enabled it and without administrator rights.

use super::quote::{systemd_command_line, windows_command_line, xml};
use super::runner_service::split_command_line;
use super::{Action, Os, System, Tolerate};
use crate::render::Level;
use std::path::{Path, PathBuf};

/// The program on Windows that starts a role without any console window: a GUI-subsystem
/// launcher next to `localrunner.exe` that starts it with a hidden console.
pub const WINDOWS_LAUNCHER: &str = "localrunnerw.exe";

/// The role an autostart entry starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// The hub of the user.
    Hub,
    /// A runner; `None` for the default runner (`runner run` without a name).
    Runner(Option<String>),
    /// The helper that freezes idle unmanaged runners of the user.
    Freezer,
}

impl Entry {
    /// The entry's name: `hub`, `runner` or `runner-<name>`.
    pub fn name(&self) -> String {
        match self {
            Entry::Hub => "hub".into(),
            Entry::Freezer => "freezer".into(),
            Entry::Runner(None) => "runner".into(),
            Entry::Runner(Some(n)) => format!("runner-{n}"),
        }
    }

    /// The systemd unit that starts the entry: `al-localrunner-<name>.service`.
    pub fn unit(&self) -> String {
        format!("al-localrunner-{}.service", self.name())
    }
}

/// What `autostart on|off` needs for a hub or runner (spec 10: under the user who enables it).
#[derive(Debug, Clone)]
pub struct AutostartInputs {
    /// Target OS.
    pub os: Os,
    /// The binary to start.
    pub exe: PathBuf,
    /// What it starts.
    pub entry: Entry,
    /// State directory of the installation.
    pub state_dir: PathBuf,
    /// Configuration directory, when it is not the state directory.
    pub config_dir: Option<PathBuf>,
    /// Home directory of the user (systemd user units, LaunchAgents).
    pub home: PathBuf,
    /// Numeric uid of the user (macOS `gui/<uid>` domain).
    pub uid: u32,
    /// The OS user (Windows: `DOMAIN\name`, the task's logon trigger and principal).
    pub user: String,
    /// The user's principal (Windows: the SID): part of the task's name, so users of one
    /// machine never replace or remove each other's tasks.
    pub principal: String,
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn role_args(a: &AutostartInputs) -> Vec<String> {
    let mut args = Vec::new();
    match &a.entry {
        Entry::Freezer => args.extend(["unmanaged", "helper", "run"].map(String::from)),
        Entry::Hub => args.extend(["hub", "run"].map(String::from)),
        Entry::Runner(name) => {
            args.extend(["runner", "run"].map(String::from));
            if let Some(n) = name {
                args.extend(["--name".to_string(), n.clone()]);
            }
        }
    }
    args.extend([
        "--background".to_string(),
        "--state-dir".into(),
        s(&a.state_dir),
    ]);
    if let Some(c) = &a.config_dir {
        args.extend(["--config-dir".to_string(), s(c)]);
    }
    args
}

/// The plist of a launchd job.
pub(crate) fn plist(label: &str, args: &[String], extra: &str) -> String {
    let items: String = args
        .iter()
        .map(|a| format!("    <string>{}</string>\n", xml(a)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{}</string>\n  \
         <key>ProgramArguments</key>\n  <array>\n{items}  </array>\n  <key>RunAtLoad</key>\n  <true/>\n{extra}{}</dict>\n</plist>\n",
        xml(label),
        super::plans::plist_open_files()
    )
}

/// Name of the Task Scheduler task of `a.entry` for `a`'s user: `Al.LocalRunner <entry>
/// <principal>`. The scheduler's folder is shared by the machine's users; the principal keeps
/// each user's tasks apart.
pub fn task_name(a: &AutostartInputs) -> String {
    format!("Al.LocalRunner {} {}", a.entry.name(), a.principal)
}

fn helper_trigger(entry: &Entry) -> &'static str {
    match entry {
        Entry::Freezer => "    <TimeTrigger>\n      <Repetition>\n        <Interval>PT1M</Interval>\n        <StopAtDurationEnd>false</StopAtDurationEnd>\n      </Repetition>\n      <StartBoundary>2020-01-01T00:00:00</StartBoundary>\n      <Enabled>true</Enabled>\n    </TimeTrigger>\n",
        Entry::Hub | Entry::Runner(_) => "",
    }
}

/// The task: started at the user's logon in the user's session with the user's ordinary
/// rights, restarted a minute after a failure, no time limit, on battery too; it runs the
/// windowless launcher. The freeze helper is also started every minute when it does not run.
pub fn task_xml(a: &AutostartInputs) -> String {
    let launcher = a.exe.with_file_name(WINDOWS_LAUNCHER);
    let user = xml(&a.user);
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\n\
  <RegistrationInfo>\n    <Description>Al.LocalRunner {entry}</Description>\n  </RegistrationInfo>\n\
  <Triggers>\n    <LogonTrigger>\n      <Enabled>true</Enabled>\n      <UserId>{user}</UserId>\n    </LogonTrigger>\n{helper_trigger}  </Triggers>\n\
  <Principals>\n    <Principal id=\"Author\">\n      <UserId>{user}</UserId>\n      <LogonType>InteractiveToken</LogonType>\n      <RunLevel>LeastPrivilege</RunLevel>\n    </Principal>\n  </Principals>\n\
  <Settings>\n    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\n    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\n    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\n    <AllowHardTerminate>true</AllowHardTerminate>\n    <StartWhenAvailable>true</StartWhenAvailable>\n    <AllowStartOnDemand>true</AllowStartOnDemand>\n    <Enabled>true</Enabled>\n    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\n    <RestartOnFailure>\n      <Interval>PT1M</Interval>\n      <Count>999</Count>\n    </RestartOnFailure>\n  </Settings>\n\
  <Actions Context=\"Author\">\n    <Exec>\n      <Command>{command}</Command>\n      <Arguments>{arguments}</Arguments>\n    </Exec>\n  </Actions>\n\
</Task>\n",
        entry = xml(&a.entry.name()),
        helper_trigger = helper_trigger(&a.entry),
        command = xml(&s(&launcher)),
        arguments = xml(&windows_command_line(&role_args(a))),
    )
}

/// The name of the systemd user unit that starts the role `argv` names (`hub run ...`,
/// `runner run [--name N] ...`), as `autostart on` registers it.
pub fn unit_for_argv(argv: &[String]) -> Option<String> {
    entry_for_argv(argv).map(|entry| entry.unit())
}

fn entry_for_argv(argv: &[String]) -> Option<Entry> {
    Some(match (argv.first()?.as_str(), argv.get(1)?.as_str()) {
        ("hub", "run") => Entry::Hub,
        ("runner", "run") => Entry::Runner(
            argv.iter()
                .position(|a| a == "--name")
                .and_then(|i| argv.get(i + 1))
                .cloned(),
        ),
        _ => return None,
    })
}

/// The launchd agent label and plist path (under `home`) that start the role `argv` names, as
/// `autostart on` registers them on macOS.
pub fn agent_for_argv(argv: &[String], home: &Path) -> Option<(String, PathBuf)> {
    let entry = entry_for_argv(argv)?;
    let label = format!("com.al-localrunner.{}", entry.name());
    let plist = home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    Some((label, plist))
}

fn user_unit(a: &AutostartInputs) -> (String, PathBuf) {
    let unit = format!("al-localrunner-{}.service", a.entry.name());
    let path = a.home.join(".config/systemd/user").join(&unit);
    (unit, path)
}

fn agent(a: &AutostartInputs) -> (String, PathBuf) {
    let label = format!("com.al-localrunner.{}", a.entry.name());
    let path = a
        .home
        .join("Library/LaunchAgents")
        .join(format!("{label}.plist"));
    (label, path)
}

/// Where the LaunchDaemons that run the freeze helper of a user without a GUI session lie (macOS);
/// each name starts with [`DAEMON_PREFIX`] and ends with the user.
pub const DAEMON_DIR: &str = "/Library/LaunchDaemons";
/// The start of the label of such a LaunchDaemon.
pub const DAEMON_PREFIX: &str = "com.al-localrunner.freezer.";

/// The label of the LaunchDaemon that runs the freeze helper as `user`.
pub fn daemon_label(user: &str) -> String {
    format!("{DAEMON_PREFIX}{user}")
}

/// The plist of the LaunchDaemon that runs the freeze helper as `user`.
pub fn daemon_path(user: &str) -> PathBuf {
    PathBuf::from(format!("{DAEMON_DIR}/{}.plist", daemon_label(user)))
}

fn daemon_stop(a: &AutostartInputs) -> Action {
    Action::run(
        "launchctl",
        &["bootout", &format!("system/{}", daemon_label(&a.user))],
    )
    .tolerating(Tolerate::Anything)
}

/// The freeze helper of `a` as a LaunchDaemon that runs as `a.user`; only root can do it. launchd
/// starts it again whenever it ends, so a command of that user can restart it without root.
pub fn daemon_on(a: &AutostartInputs) -> Vec<Action> {
    let path = daemon_path(&a.user);
    let extra = format!(
        "  <key>UserName</key>\n  <string>{}</string>\n  <key>EnvironmentVariables</key>\n  <dict>\n    <key>HOME</key>\n    <string>{}</string>\n  </dict>\n  <key>KeepAlive</key>\n  <true/>\n",
        xml(&a.user),
        xml(&s(&a.home))
    );
    vec![
        daemon_stop(a),
        Action::WriteFile {
            path: path.clone(),
            contents: plist(&daemon_label(&a.user), &with_exe(a), &extra),
        },
        Action::run("launchctl", &["bootstrap", "system", &s(&path)]),
    ]
}

/// Removes the LaunchDaemon of `a.user`; only root can do it.
pub fn daemon_off(a: &AutostartInputs) -> Vec<Action> {
    vec![daemon_stop(a), Action::RemoveFile(daemon_path(&a.user))]
}

/// The state directory the helper of the LaunchDaemon `definition` serves.
pub fn daemon_state_dir(definition: &str) -> Option<PathBuf> {
    let (_, args) = definition_command(definition, Os::MacOs)?;
    let at = args.iter().position(|a| a == "--state-dir")?;
    args.get(at + 1).map(PathBuf::from)
}

/// The binary the LaunchDaemon `definition` starts.
pub fn daemon_program(definition: &str) -> Option<PathBuf> {
    definition_command(definition, Os::MacOs).map(|(program, _)| PathBuf::from(program))
}

fn with_exe(a: &AutostartInputs) -> Vec<String> {
    let mut args = vec![s(&a.exe)];
    args.extend(role_args(a));
    args
}

fn restart_key(entry: &Entry) -> &'static str {
    match entry {
        Entry::Freezer => "  <key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>\n",
        Entry::Hub | Entry::Runner(_) => "",
    }
}

fn unit_restart(entry: &Entry) -> (&'static str, &'static str) {
    match entry {
        Entry::Freezer => (
            "StartLimitIntervalSec=0\n",
            "Restart=always\nRestartSec=5\n",
        ),
        Entry::Hub | Entry::Runner(_) => ("", "Restart=on-failure\n"),
    }
}

/// Autostart on: the task, unit or agent of `a.entry`. The manager starts a dead freeze helper again
/// without a limit, since it may have left a listener frozen; the pause of systemd before that lets a
/// command that ends the helper on purpose see that it ended.
pub fn autostart_on(a: &AutostartInputs) -> Vec<Action> {
    match a.os {
        Os::Windows => {
            let file = a
                .state_dir
                .join(format!("autostart-{}.xml", a.entry.name()));
            vec![
                Action::WriteUtf16 {
                    path: file.clone(),
                    contents: task_xml(a),
                },
                Action::run(
                    "schtasks",
                    &["/Create", "/TN", &task_name(a), "/XML", &s(&file), "/F"],
                ),
                Action::RemoveFile(file),
            ]
        }
        Os::Linux => {
            let (unit, path) = user_unit(a);
            let (limit, restart) = unit_restart(&a.entry);
            let contents = format!(
                "[Unit]\nDescription=Al.LocalRunner {}\n{limit}\n[Service]\nType=simple\nExecStart={}\n\
                 {restart}{}\n[Install]\nWantedBy=default.target\n",
                a.entry.name(),
                systemd_command_line(&with_exe(a)),
                super::plans::unit_open_files()
            );
            vec![
                Action::WriteFile { path, contents },
                Action::run("systemctl", &["--user", "daemon-reload"]),
                Action::run("systemctl", &["--user", "enable", &unit]),
            ]
        }
        Os::MacOs => {
            let (label, path) = agent(a);
            let domain = format!("gui/{}", a.uid);
            vec![
                Action::WriteFile {
                    path: path.clone(),
                    contents: plist(&label, &with_exe(a), restart_key(&a.entry)),
                },
                Action::run("launchctl", &["bootout", &format!("{domain}/{label}")])
                    .tolerating(Tolerate::Anything),
                Action::run("launchctl", &["bootstrap", &domain, &s(&path)]),
            ]
        }
    }
}

/// Raises the open-file limit in `definition`, the unit or agent an older version wrote, right
/// before the entry is started; `running` is what the service manager says of it. launchd takes the
/// new definition only when it loads the agent again, which ends its process and starts it, so an
/// agent not known to be stopped is left alone.
pub fn raise_before_start(
    system: &dyn System,
    os: Os,
    definition: &Path,
    uid: u32,
    running: Option<bool>,
) -> Result<(), String> {
    if os == Os::MacOs && running != Some(false) {
        return Ok(());
    }
    raise_definition(system, os, definition, reload(os, definition, uid))
}

fn raise_definition(
    system: &dyn System,
    os: Os,
    definition: &Path,
    reload: Vec<Action>,
) -> Result<(), String> {
    if os == Os::Windows {
        return Ok(());
    }
    system.apply(&Action::RaiseOpenFiles {
        path: definition.to_path_buf(),
        reload,
        otherwise: Vec::new(),
    })
}

fn reload(os: Os, definition: &Path, uid: u32) -> Vec<Action> {
    match os {
        Os::Windows => Vec::new(),
        Os::Linux => vec![Action::run("systemctl", &["--user", "daemon-reload"])],
        Os::MacOs => {
            let label = definition.file_stem().unwrap_or_default().to_string_lossy();
            let domain = format!("gui/{uid}");
            vec![
                Action::run("launchctl", &["bootout", &format!("{domain}/{label}")])
                    .tolerating(Tolerate::Anything),
                Action::run("launchctl", &["bootstrap", &domain, &s(definition)]),
            ]
        }
    }
}

/// Raises the open-file limit in the definitions of `entries` that an older version wrote for the
/// same installation, and restarts nothing, since jobs may run: the limit applies from the next
/// start of an entry. The lines for the report.
pub fn raise_entries(system: &dyn System, entries: &[AutostartInputs]) -> Vec<(Level, String)> {
    let mut lines = Vec::new();
    for a in entries {
        let (path, reload, by_hand) = match a.os {
            Os::Windows => continue,
            Os::Linux => {
                let (unit, path) = user_unit(a);
                let reload = reload(a.os, &path, a.uid);
                (path, reload, format!("systemctl --user restart {unit}"))
            }
            Os::MacOs => {
                let (label, path) = agent(a);
                let by_hand = format!(
                    "launchctl bootout gui/{uid}/{label}; launchctl bootstrap gui/{uid} {}",
                    path.display(),
                    uid = a.uid
                );
                (path, Vec::new(), by_hand)
            }
        };
        let old = read_definition(a)
            .is_some_and(|d| points_at(&d, a) && super::plans::with_open_files(a.os, &d).is_some());
        if !old {
            continue;
        }
        let name = a.entry.name();
        let files = super::plans::OPEN_FILES;
        lines.push(match raise_definition(system, a.os, &path, reload) {
            Ok(()) => (
                Level::Info,
                format!(
                    "autostart entry {name}: its limit of open files is raised to {files} from its next start; if it runs now, apply it when its jobs have ended: {by_hand}"
                ),
            ),
            Err(e) => (
                Level::Warn,
                format!(
                    "autostart entry {name}: its limit of open files stays below {files}: {e}; when its jobs have ended run `localrunner autostart on`"
                ),
            ),
        });
    }
    lines
}

/// Starts the entry of `a` now, after [`autostart_on`]; a running one is started again.
pub fn autostart_start(a: &AutostartInputs) -> Vec<Action> {
    match a.os {
        Os::Windows => vec![Action::run("schtasks", &["/Run", "/TN", &task_name(a)])],
        Os::Linux => vec![Action::run(
            "systemctl",
            &["--user", "restart", &user_unit(a).0],
        )],
        Os::MacOs => Vec::new(),
    }
}

/// Whether `definition` starts the installation of `a` with the very binary of `a`.
pub fn starts(definition: &str, a: &AutostartInputs) -> bool {
    let exe = match a.os {
        Os::Windows => a.exe.with_file_name(WINDOWS_LAUNCHER),
        _ => a.exe.clone(),
    };
    points_at(definition, a)
        && definition_command(definition, a.os)
            .is_some_and(|(program, _)| Path::new(program.trim_matches('"')) == exe)
}

/// Whether `definition`, the task XML, unit or agent of `a.entry` as the OS holds it, starts
/// the installation of `a`: a `localrunner` binary or its launcher, wherever it lies, with the
/// same role and runner name, state directory and configuration directory. `false` when that cannot be told.
pub fn points_at(definition: &str, a: &AutostartInputs) -> bool {
    let Some((program, found)) = definition_command(definition, a.os) else {
        return false;
    };
    if !is_localrunner(&program, a.os) {
        return false;
    }
    let ours = role_args(a);
    let is_dir = |i: usize| i > 0 && matches!(ours[i - 1].as_str(), "--state-dir" | "--config-dir");
    found.len() == ours.len()
        && found.iter().zip(&ours).enumerate().all(|(i, (f, o))| {
            if is_dir(i) {
                same_directory(f, o)
            } else {
                f == o
            }
        })
}

fn same_directory(a: &str, b: &str) -> bool {
    let (a, b) = (Path::new(a), Path::new(b));
    if !a.has_root() || !b.has_root() {
        return false;
    }
    a.components().eq(b.components())
        || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn unxml(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn between<'t>(text: &'t str, open: &str, close: &str) -> Option<&'t str> {
    let rest = &text[text.find(open)? + open.len()..];
    Some(&rest[..rest.find(close)?])
}

fn is_localrunner(program: &str, os: Os) -> bool {
    let program = program.trim_matches('"');
    match os {
        Os::Windows => {
            let file = program.rsplit(['/', '\\']).next().unwrap_or_default();
            ["localrunner", "localrunner.exe", WINDOWS_LAUNCHER]
                .iter()
                .any(|name| file.eq_ignore_ascii_case(name))
        }
        _ => program.rsplit('/').next() == Some("localrunner"),
    }
}

pub(super) fn definition_command(definition: &str, os: Os) -> Option<(String, Vec<String>)> {
    let mut words = match os {
        Os::Windows => {
            let program = unxml(between(definition, "<Command>", "</Command>")?);
            let line = unxml(between(definition, "<Arguments>", "</Arguments>")?);
            let mut words = split_command_line(&format!("x {line}"));
            words[0] = program;
            words
        }
        Os::Linux => {
            let line = definition
                .lines()
                .find_map(|l| l.strip_prefix("ExecStart="))?;
            systemd_words(line)?
        }
        Os::MacOs => {
            let mut rest = between(definition, "<array>", "</array>")?;
            let mut words = Vec::new();
            while let Some(word) = between(rest, "<string>", "</string>") {
                words.push(unxml(word));
                rest = &rest[rest.find("</string>")? + "</string>".len()..];
            }
            words
        }
    };
    if words.is_empty() {
        return None;
    }
    let args = words.split_off(1);
    Some((words.pop()?, args))
}

fn systemd_words(line: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut chars = line.trim().chars().peekable();
    while chars.peek().is_some() {
        let quote = chars.next_if(|c| matches!(c, '"' | '\''));
        if quote.is_none() && words.is_empty() {
            while chars.next_if(|c| "-@+!:".contains(*c)).is_some() {}
        }
        let mut word = String::new();
        loop {
            let next = match quote {
                Some(_) => Some(chars.next()?),
                None => chars.next_if(|c| !c.is_whitespace()),
            };
            match next {
                None => break,
                Some(c) if Some(c) == quote => break,
                Some('\\') => word.push(chars.next()?),
                Some(c @ ('%' | '$')) => {
                    chars.next_if_eq(&c)?;
                    word.push(c);
                }
                Some(c) => word.push(c),
            }
        }
        words.push(word);
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
    }
    Some(words)
}

/// The definition of the autostart entry of `a.entry` as the OS holds it: the XML of the
/// scheduler task, the unit or the agent; `None` when it cannot be read.
pub fn read_definition(a: &AutostartInputs) -> Option<String> {
    let path = match a.os {
        Os::Windows => {
            let schtasks = super::programs::program_path("schtasks").ok()?;
            let out = std::process::Command::new(schtasks)
                .args(["/Query", "/TN", &task_name(a), "/XML"])
                .output()
                .ok()?;
            return out.status.success().then(|| decoded(&out.stdout));
        }
        Os::Linux => user_unit(a).1,
        Os::MacOs => agent(a).1,
    };
    std::fs::read_to_string(path).ok()
}

fn decoded(bytes: &[u8]) -> String {
    match bytes.strip_prefix(&[0xff, 0xfe]) {
        Some(wide) => String::from_utf16_lossy(
            &wide
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes(*p))
                .collect::<Vec<_>>(),
        ),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Removes the autostart entry of `a.entry` and nothing else; one that does not exist is fine. The
/// freeze helper is stopped too on Linux, since systemd starts it again whenever it ends.
pub fn autostart_off(a: &AutostartInputs) -> Vec<Action> {
    match a.os {
        Os::Windows => {
            vec![
                Action::run("schtasks", &["/Delete", "/TN", &task_name(a), "/F"])
                    .tolerating(Tolerate::Anything),
            ]
        }
        Os::Linux => {
            let (unit, path) = user_unit(a);
            let mut disable = vec!["--user", "disable"];
            if a.entry == Entry::Freezer {
                disable.push("--now");
            }
            disable.push(&unit);
            vec![
                Action::run("systemctl", &disable).tolerating(Tolerate::Anything),
                Action::RemoveFile(path),
                Action::run("systemctl", &["--user", "daemon-reload"])
                    .tolerating(Tolerate::Anything),
            ]
        }
        Os::MacOs => {
            let (label, path) = agent(a);
            vec![
                Action::run("launchctl", &["bootout", &format!("gui/{}/{label}", a.uid)])
                    .tolerating(Tolerate::Anything),
                Action::RemoveFile(path),
            ]
        }
    }
}
