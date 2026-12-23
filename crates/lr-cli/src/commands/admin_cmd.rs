//! Broker administration from the CLI: over the broker's local admin channel only
//! (spec 3.9); `policy check` reads the file itself and needs no broker.

use super::confirm::{proceed, Console, Stdio, Strength};
use crate::ipc_client::IpcClient;
use crate::paths::Layout;
use crate::render::{Card, Cell, Level, Out, Report, Table};
use lr_broker::policy::{accepted_risk_lines, check, explain_rules, load};
use lr_proto::{AdminReply, AdminRequest};
use std::path::{Path, PathBuf};

fn print_findings(
    warnings: &[impl std::fmt::Display],
    rules: &[impl std::fmt::Display],
    last: Option<(Level, String)>,
) {
    let mut report = Report::new();
    for w in warnings {
        report.line(Level::Warn, w.to_string());
    }
    for r in rules {
        let text = r.to_string();
        match text.starts_with("accepted risk") {
            true => report.line(Level::Info, text),
            false => report.line(Level::Info, format!("rule: {text}")),
        }
    }
    if let Some((level, text)) = last {
        report.line(level, text);
    }
    for line in report.lines(&Out::detect()) {
        println!("{line}");
    }
}

/// What the running broker says about its policy file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokerPolicy {
    /// The `policy.toml` the broker uses.
    pub path: String,
    /// Warnings about the file.
    pub warnings: Vec<String>,
    /// One line per rule.
    pub rules: Vec<String>,
}

/// The file the running broker uses, its warnings and rules, or its refusal; `None` when the
/// admin channel of the broker cannot be reached (no broker, or no right to use the channel).
pub async fn broker_policy(layout: &Layout) -> Option<Result<BrokerPolicy, String>> {
    let client = IpcClient::connect_broker_admin(&layout.admin_ipc())
        .await
        .ok()?;
    let reply = client
        .call::<_, AdminReply>(&AdminRequest::PolicyCheck)
        .await;
    client.close().await;
    Some(match reply {
        Ok(AdminReply::Policy {
            path,
            warnings,
            rules,
        }) => Ok(BrokerPolicy {
            path,
            warnings,
            rules,
        }),
        Ok(AdminReply::Failed { message }) => Err(message),
        Ok(other) => Err(format!("unexpected answer: {other:?}")),
        Err(e) => Err(e),
    })
}

/// Whether the broker service accepts connections on its local channel, which is open to
/// every local user: it answers even when its admin channel is closed to this user.
pub async fn service_running(layout: &Layout) -> bool {
    let Ok(server) = crate::os_service::broker_servers() else {
        return false;
    };
    lr_abstractions::Dialer::dial(&lr_net::IpcDialer::new(server), &layout.broker_ipc(), None)
        .await
        .is_ok()
}

/// The text for a broker service that is running while its policy cannot be read here.
pub fn service_running_note() -> String {
    format!(
        "the broker service is running; its policy ({}) is not readable without administrator rights, so it is not checked here",
        crate::paths::service_root().join("policy.toml").display()
    )
}

/// The warning for a broker service that cannot be asked: the user's `policy.toml` is not the
/// one the service loads.
pub fn service_policy_note(layout: &Layout) -> Option<String> {
    layout.broker_is_service().then(|| {
        format!(
            "the broker service cannot be asked (it is stopped, or its admin channel is closed to this user), so this is not the file it uses (the service loads {})",
            crate::paths::service_root().join("policy.toml").display()
        )
    })
}

/// The warning for a broker service that cannot be asked: the file it loads is checked instead
/// of the user's own `policy.toml`.
pub fn service_file_note() -> String {
    format!(
        "the broker service cannot be asked (it is stopped, or its admin channel is closed to this user), so the file it loads is checked: {}",
        crate::paths::service_root().join("policy.toml").display()
    )
}

/// The file `policy check` reads without an argument and its text, read with `read`; a missing
/// file is an empty policy, a refused read of the service file names the rights it needs. The
/// third value is the warning that the service's file is checked; it exists only when the read
/// succeeded.
pub fn read_broker_policy(
    layout: &Layout,
    service_installed: bool,
    read: impl Fn(&Path) -> std::io::Result<String>,
) -> Result<(PathBuf, String, Option<String>), String> {
    let path = crate::config_edit::resolve_with(
        layout,
        &crate::config_edit::Target::Broker,
        service_installed,
    )?;
    match read(&path) {
        Ok(text) => Ok((path, text, service_installed.then(service_file_note))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok((path, String::new(), service_installed.then(service_file_note)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(format!(
            "{}: {e}; this file of the broker service needs administrator rights to read: run `localrunner policy check` elevated (an administrator terminal on Windows, sudo on Linux and macOS)",
            path.display()
        )),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// `policy check [file]`: errors stop the file, shadowed rules and the like are warnings.
/// Without a file the running broker is asked which `policy.toml` it uses and checks that one.
pub async fn policy_check(layout: &Layout, file: Option<PathBuf>) -> Result<i32, String> {
    if file.is_none() {
        if let Some(answer) = broker_policy(layout).await {
            return match answer {
                Ok(BrokerPolicy {
                    path,
                    warnings,
                    rules,
                }) => {
                    let last = format!("{path}: valid (the file the running broker uses)");
                    print_findings(&warnings, &rules, Some((Level::Ok, last)));
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("{e}");
                    Ok(1)
                }
            };
        }
    }
    let (path, text) = match file {
        Some(f) => match std::fs::read_to_string(&f) {
            Ok(t) => (f, t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (f, String::new()),
            Err(e) => return Err(format!("{}: {e}", f.display())),
        },
        None => {
            let (path, text, note) = read_broker_policy(layout, layout.broker_is_service(), |p| {
                std::fs::read_to_string(p)
            })?;
            if let Some(note) = note {
                print_findings(&[note], &[] as &[String], None);
            }
            (path, text)
        }
    };
    match load(&text) {
        Err(e) => {
            eprintln!("{e}");
            Ok(1)
        }
        Ok(policy) => {
            let warnings = check(&policy, &crate::host::resources());
            let rules: Vec<String> = explain_rules(&policy)
                .into_iter()
                .chain(accepted_risk_lines(&policy))
                .collect();
            let last = format!("{}: valid", path.display());
            print_findings(&warnings, &rules, Some((Level::Ok, last)));
            Ok(0)
        }
    }
}

/// `runner remove` or `client remove` as the command line runs it (see [`remove_asked`]).
pub async fn remove_cli(layout: &Layout, req: AdminRequest, yes: bool) -> Result<i32, String> {
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    remove_asked(layout, req, yes, &mut console).await
}

/// Sends the removal `req` (`RunnerRemove` or `ClientRemove`) after asking, because it revokes
/// a key (`yes` answers); a refusal or a "no" ends before the broker is reached.
pub async fn remove_asked(
    layout: &Layout,
    req: AdminRequest,
    yes: bool,
    console: &mut Console<'_>,
) -> Result<i32, String> {
    let (kind, name) = match &req {
        AdminRequest::RunnerRemove { name } => ("runner", name),
        AdminRequest::ClientRemove { name } => ("client", name),
        _ => return simple(layout, req).await,
    };
    let action = format!("{kind} remove revokes the key of {kind} {name}");
    let question = format!("remove {kind} {name} and revoke its key? It needs a new join code.");
    if !proceed(&action, &question, Strength::Destructive, yes, console)? {
        return Ok(1);
    }
    simple(layout, req).await
}

/// `policy reload`: applies the file of the broker and names it.
pub async fn policy_reload(layout: &Layout) -> Result<i32, String> {
    let code = simple(layout, AdminRequest::PolicyReload).await?;
    if code == 0 {
        if let Some(Ok(found)) = broker_policy(layout).await {
            println!("policy: {}", found.path);
        }
    }
    Ok(code)
}

/// Whether `cause` says the OS refused access (not that nothing listens).
pub fn access_denied(cause: &str) -> bool {
    [
        "os error 5",
        "os error 13",
        "ermission denied",
        "ccess is denied",
    ]
    .iter()
    .any(|m| cause.contains(m))
}

/// The error for an admin channel that cannot be opened: a refused access names the cause and
/// what to do about it.
pub fn unreachable_message(cause: &str) -> String {
    let denied = access_denied(cause);
    let base = format!("the broker admin channel is not reachable: {cause}");
    if denied {
        format!(
            "{base}\nthe admin channel is open only to an administrator (Windows) or to the OS user of the broker (Unix): \
             run this command from an elevated shell or as that user (a broker service on Unix: sudo -u al-localrunner /usr/local/libexec/al-localrunner/localrunner <command>). To hand a join code to another user, \
             add --code-file <file> to `broker add` and give the file to `runner join --code-file`"
        )
    } else {
        base
    }
}

/// Writes `code` and a newline to the new file `path`, private to its owner where the OS has
/// such modes; an existing file is never overwritten.
pub fn write_code_file(path: &Path, code: &str) -> Result<(), String> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{}: already exists; give a new file", path.display())
        } else {
            format!("{}: {e}", path.display())
        }
    })?;
    writeln!(file, "{code}").map_err(|e| format!("{}: {e}", path.display()))
}

async fn call(layout: &Layout, req: &AdminRequest) -> Result<AdminReply, String> {
    let client = IpcClient::connect_broker_admin(&layout.admin_ipc())
        .await
        .map_err(|e| unreachable_message(&e.to_string()))?;
    let reply = client.call(req).await;
    client.close().await;
    reply
}

/// `broker add`: prints the join code, or with `code_file` writes it to that new file and
/// prints the rest, so the code does not appear on the screen of the administrator.
pub async fn broker_add(
    layout: &Layout,
    req: AdminRequest,
    code_file: Option<PathBuf>,
) -> Result<i32, String> {
    show(call(layout, &req).await?, code_file.as_deref())
}

/// Sends one admin command to the broker of this installation and prints the answer.
pub async fn simple(layout: &Layout, req: AdminRequest) -> Result<i32, String> {
    show(call(layout, &req).await?, None)
}

fn show(reply: AdminReply, code_file: Option<&Path>) -> Result<i32, String> {
    match reply {
        AdminReply::Ok { warnings } => {
            print_findings(
                &warnings,
                &[] as &[String],
                Some((Level::Ok, "done".into())),
            );
            Ok(0)
        }
        AdminReply::Policy {
            path,
            warnings,
            rules,
        } => {
            print_findings(
                &warnings,
                &rules,
                Some((Level::Info, format!("policy: {path}"))),
            );
            Ok(0)
        }
        AdminReply::JoinCode {
            address,
            code,
            fingerprint,
            expires_at,
        } => {
            let mut card = Card::new();
            card.row("address", address);
            match code_file {
                Some(path) => {
                    write_code_file(path, &code)?;
                    card.row("code", format!("written to {}", path.display()));
                }
                None => card.row("code", code),
            }
            card.row("fingerprint", fingerprint);
            card.row("expires at", format!("{} (unix ms)", expires_at.0));
            for line in card.lines(&Out::detect()) {
                println!("{line}");
            }
            Ok(0)
        }
        AdminReply::Names {
            names,
            labels,
            secrets,
        } => {
            let mut head = vec!["NAME"];
            if !labels.is_empty() {
                head.push("LABEL");
            }
            if !secrets.is_empty() {
                head.push("SECRETS");
            }
            let mut table = Table::new(&head);
            for (i, n) in names.into_iter().enumerate() {
                let mut row = vec![Cell::plain(n)];
                if let Some(l) = labels.get(i) {
                    row.push(Cell::plain(l.clone()));
                }
                if !secrets.is_empty() {
                    let s = secrets.get(i).map(|s| s.join(", ")).unwrap_or_default();
                    row.push(Cell::plain(if s.is_empty() { "-".to_string() } else { s }));
                }
                table.row(row);
            }
            let lines = table.lines(&Out::detect());
            if lines.is_empty() {
                println!("(none)");
            }
            for line in lines {
                println!("{line}");
            }
            Ok(0)
        }
        AdminReply::Failed { message } => {
            eprintln!("{message}");
            Ok(1)
        }
    }
}
