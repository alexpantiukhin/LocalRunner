//! `secret set|list|remove`: the secrets of a runner without touching its `runner.toml` by hand.
//! A value lives in a private file of the state directory and `[secret.NAME] from = "file:..."`
//! points at it, so it survives restarts, `upgrade` and OS services; the value is never printed.

use super::config_cmd::{edit_with, Edit, EditArgs};
use crate::config_edit::{edit_file, EditFile, Elevator, RoleControl, Target};
use crate::paths::Layout;
use crate::runner_file::same_file;
use lr_proto::WireSecret;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Where `secret set` takes the value from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueSource {
    /// Standard input, up to the end of the stream.
    Stdin,
    /// A file with the value.
    File(PathBuf),
}

/// One `secret set` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetArgs {
    /// The runner whose `runner.toml` gets the secret.
    pub runner: String,
    /// The secret name.
    pub name: String,
    /// Where the value comes from.
    pub source: ValueSource,
    /// Show the change and write nothing.
    pub dry_run: bool,
    /// Restart the role when the key applies only at its next start.
    pub restart: bool,
}

/// Whether `name` can be a secret name and a file name: letters, digits, `-` and `_`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The file that holds the value of secret `name` of runner `runner`; when the template or
/// another runner names it, `secret set` uses `<name>.2` (and so on) beside it instead.
pub fn secret_file(layout: &Layout, runner: &str, name: &str) -> PathBuf {
    layout.root.join("secrets").join(runner).join(name)
}

fn read_value(source: &ValueSource, stdin: &mut dyn Read) -> Result<String, String> {
    let mut bytes = Vec::new();
    match source {
        ValueSource::Stdin => stdin
            .read_to_end(&mut bytes)
            .map_err(|e| format!("standard input: {e}"))?,
        ValueSource::File(path) => std::fs::File::open(path)
            .and_then(|mut f| f.read_to_end(&mut bytes))
            .map_err(|e| format!("{}: {e}", path.display()))?,
    };
    let text = String::from_utf8(bytes).map_err(|_| "the value is not UTF-8 text".to_string())?;
    let value = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text)
        .to_string();
    if value.is_empty() {
        return Err("the value is empty: nothing was written".into());
    }
    Ok(value)
}

fn write_private(path: &Path, value: &str) -> Result<(), String> {
    let dir = path.parent().ok_or("no directory for the secret file")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        let _ = std::fs::set_permissions(dir, private);
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    file.write_all(value.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// `secret set`: checks the name and the value, writes the private file, then sets
/// `secret.NAME.from` in the runner's file with the diff, backup and reload of `config set`. A
/// value file that the template, another runner or another secret names is left as it is: this
/// secret gets a file of its own. When a config that could name it does not read, nothing is written.
#[allow(clippy::too_many_arguments)]
pub async fn set_with(
    layout: &Layout,
    args: SetArgs,
    elevated_child: bool,
    elevator: &dyn Elevator,
    roles: &dyn RoleControl,
    stdin: &mut dyn Read,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    if !valid_name(&args.name) {
        return Err(format!(
            "secret name {:?}: use letters, digits, - and _ only",
            args.name
        ));
    }
    let target = Target::Runner(args.runner.clone());
    let file = edit_file(layout, &target)?;
    let value = read_value(&args.source, stdin)?;
    let path = own_value_file(layout, &args.runner, &args.name, &file)?;
    let existed = path.exists();
    let from = format!("file:{}", path.display());
    if args.dry_run {
        let _ = writeln!(
            out,
            "would write the value of {} to {} (private to its owner)",
            args.name,
            path.display()
        );
    } else {
        write_private(&path, &value)?;
    }
    let edit = EditArgs {
        target,
        edit: Edit::Set {
            key: format!("secret.{}.from", args.name),
            value: from,
            string: true,
        },
        dry_run: args.dry_run,
        restart: args.restart,
        expected_before: None,
    };
    let result = edit_with(layout, edit, elevated_child, elevator, roles, out, err).await;
    let failed = !matches!(result, Ok(0)) && !args.dry_run && !existed;
    if failed && values_named(layout, None).is_ok_and(|n| config_naming(&n, &path).is_none()) {
        let _ = std::fs::remove_file(&path);
    }
    result
}

fn named_values(file: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let fail = |e: String| {
        format!(
            "cannot tell which secret value files {} names, so none is touched: {e}",
            file.display()
        )
    };
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(fail(e.to_string())),
    };
    let table = text
        .parse::<toml::Table>()
        .map_err(|e| fail(e.message().to_string()))?;
    let Some(secrets) = table.get("secret").and_then(toml::Value::as_table) else {
        return Ok(Vec::new());
    };
    Ok(secrets
        .iter()
        .filter_map(|(name, entry)| {
            let value = entry.get("from")?.as_str()?.strip_prefix("file:")?;
            Some((name.clone(), PathBuf::from(value)))
        })
        .collect())
}

struct NamedValue {
    config: PathBuf,
    value: PathBuf,
}

fn values_named(layout: &Layout, except: Option<(&Path, &str)>) -> Result<Vec<NamedValue>, String> {
    let mut configs = vec![layout.config_file("runner.toml")];
    for runner in layout.runner_names() {
        configs.extend(crate::runner_file::in_use(layout, &runner)?);
        configs.push(layout.runner_dir(&runner).join("runner.toml"));
    }
    let mut out = Vec::new();
    for config in configs {
        let edited = except
            .filter(|(path, _)| same_file(path, &config))
            .map(|(_, secret)| secret);
        let named = named_values(&config)?
            .into_iter()
            .filter(|(secret, _)| edited != Some(secret.as_str()));
        out.extend(named.map(|(_, value)| NamedValue {
            config: config.clone(),
            value,
        }));
    }
    Ok(out)
}

fn config_naming<'a>(named: &'a [NamedValue], value: &Path) -> Option<&'a Path> {
    named
        .iter()
        .find(|n| same_file(&n.value, value))
        .map(|n| n.config.as_path())
}

fn is_value_file_of(name: &str, file: &Path) -> bool {
    let Some(rest) = file
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(|f| f.strip_prefix(name))
    else {
        return false;
    };
    rest.is_empty()
        || rest
            .strip_prefix('.')
            .is_some_and(|n| n.parse::<u32>().is_ok())
}

fn made_value_file(
    layout: &Layout,
    runner: &str,
    name: &str,
    source: &Path,
) -> Result<Option<PathBuf>, String> {
    let dir = layout.root.join("secrets").join(runner);
    Ok(named_values(source)?
        .into_iter()
        .find(|(secret, _)| secret == name)
        .map(|(_, value)| value)
        .filter(|value| {
            is_value_file_of(name, value) && value.parent().is_some_and(|p| same_file(p, &dir))
        }))
}

fn own_value_file(
    layout: &Layout,
    runner: &str,
    name: &str,
    file: &EditFile,
) -> Result<PathBuf, String> {
    let others = values_named(layout, Some((&file.path, name)))?;
    let first = secret_file(layout, runner, name);
    let numbered = (2u32..).map(|n| first.with_file_name(format!("{name}.{n}")));
    Ok(made_value_file(layout, runner, name, file.source())?
        .into_iter()
        .chain([first.clone()])
        .chain(numbered)
        .find(|value| config_naming(&others, value).is_none())
        .unwrap_or(first))
}

/// `secret remove`: takes `secret.NAME` out of the runner's file and deletes the value file
/// `secret set` made for it, unless the template, another runner or another secret still names it. A
/// file the entry did not name is never deleted. When the entry names a value file and a config
/// that could name it too does not read, nothing is changed.
#[allow(clippy::too_many_arguments)]
pub async fn remove_with(
    layout: &Layout,
    runner: &str,
    name: &str,
    dry_run: bool,
    restart: bool,
    elevated_child: bool,
    elevator: &dyn Elevator,
    roles: &dyn RoleControl,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    let target = Target::Runner(runner.to_string());
    let file = edit_file(layout, &target)?;
    let made = made_value_file(layout, runner, name, file.source())?.filter(|v| v.is_file());
    if made.is_some() {
        values_named(layout, Some((&file.path, name)))?;
    }
    let edit = EditArgs {
        target,
        edit: Edit::Unset {
            key: format!("secret.{name}"),
        },
        dry_run,
        restart,
        expected_before: None,
    };
    let result = edit_with(layout, edit, elevated_child, elevator, roles, out, err).await;
    let removed = matches!(result, Ok(0)) && !dry_run;
    if let Some(own) = made.filter(|_| removed) {
        let named = values_named(layout, None)?;
        if let Some(file) = config_naming(&named, &own) {
            let _ = writeln!(
                out,
                "the value file {} is kept: {} still names it",
                own.display(),
                file.display()
            );
            return result;
        }
        std::fs::remove_file(&own).map_err(|e| format!("{}: {e}", own.display()))?;
    }
    result
}

/// `secret list`: the secrets each runner reports, as the runner sees them, for the runners of
/// every broker the hub knows (or of `broker` only); never a value. The hub must be running.
pub async fn list_lines(
    layout: &Layout,
    runner: Option<&str>,
    broker: Option<&str>,
) -> Result<Vec<String>, String> {
    let client = super::jobs::hub(layout).await?;
    let known = super::view::known_brokers(&client).await;
    let result = match (known, broker) {
        (Err(e), _) => Err(e),
        (Ok(known), Some(b)) if !known.iter().any(|k| k.name == b) => {
            Err(format!("broker {b} is not known to this hub"))
        }
        _ => super::read_cmd::fetch_runners(&client, broker).await,
    };
    client.close().await;
    let (per, problems) = result?;
    list_with_problems(per, &problems, runner, broker)
}

/// [`list_from_report`] plus the `problems` of the brokers that could not be asked. A named
/// runner that no reachable broker reports is "not known to any broker" only when every broker
/// answered; when one did not, the search is incomplete and the error names the brokers that
/// could not be asked.
pub fn list_with_problems(
    per: Vec<(String, Vec<lr_proto::RunnerInfo>)>,
    problems: &[String],
    runner: Option<&str>,
    broker: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut lines = match list_from_report(per, runner, broker) {
        Ok(lines) => lines,
        Err(e) => {
            let down: Vec<&str> = problems
                .iter()
                .map(String::as_str)
                .filter(|p| p.contains("unreachable"))
                .collect();
            return match (runner, down.is_empty()) {
                (Some(w), false) => Err(format!(
                    "runner {w} not found on the reachable brokers; {}",
                    down.join("; ")
                )),
                _ => Err(e),
            };
        }
    };
    lines.extend(problems.iter().cloned());
    Ok(lines)
}

/// The lines of `secret list` for what the runners of each broker report (`per`: broker name,
/// its runners), optionally of one `runner` only. A runner that does not answer is shown as
/// not responding, without secrets; the broker is printed in the row when runners of several
/// brokers share a name.
pub fn list_from_report(
    per: Vec<(String, Vec<lr_proto::RunnerInfo>)>,
    runner: Option<&str>,
    broker: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut rows: Vec<(String, String, lr_proto::RunnerInfo)> = Vec::new();
    for (from, runners) in per
        .into_iter()
        .filter(|(b, _)| broker.is_none_or(|w| w == b))
    {
        for r in runners {
            let name = r.name.trim_start_matches("local:").to_string();
            if runner.is_none_or(|w| w.trim_start_matches("local:") == name) {
                rows.push((name, from.clone(), r));
            }
        }
    }
    if let (Some(w), true) = (runner, rows.is_empty()) {
        return Err(format!("runner {w} is not known to any broker"));
    }
    rows.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    let mut lines = Vec::new();
    for (name, broker, r) in &rows {
        let clash = rows.iter().filter(|o| &o.0 == name).count() > 1;
        let who = match clash {
            true => format!("{name} ({broker})"),
            false => name.clone(),
        };
        if !r.online {
            lines.push(format!("{who}  not responding"));
            continue;
        }
        for (secret, w) in &r.caps.secrets {
            lines.push(format!("{who}  {secret}  {}  {}", w.source, state_text(w)));
        }
    }
    if lines.is_empty() {
        lines.push("(no secrets)".into());
    }
    Ok(lines)
}

fn state_text(w: &WireSecret) -> String {
    match w.source.as_str() {
        "keychain" => "not checked by the runner".to_string(),
        _ => format!(
            "{}{}",
            if w.set { "available" } else { "not available" },
            w.checked_at.map_or(String::new(), |at| format!(
                ", checked {}",
                super::timefmt::format_time(lr_core::Timestamp(at))
            ))
        ),
    }
}
