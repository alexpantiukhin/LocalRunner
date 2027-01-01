//! `restart <runners>`: the runners finish their jobs and stop, then the same runners start
//! again, so the user does not chain `down --wait` and `up` by hand.

use crate::commands::confirm::{Console, Stdio};
use crate::commands::down_cmd::{
    self, IpcRoles, Roles, ServiceRunner, Target, RESTART_SERVICE_AGAIN, SERVICES_WITHIN,
};
use crate::commands::rights_helper::{Phase, Steps};
use crate::commands::slow::Ticker;
use crate::commands::up_cmd;
use crate::os_service::runner_service::{draining_line, service_name, unreachable_line};
use crate::os_service::state::named_restart_command;
use crate::os_service::Os;
use crate::paths::Layout;
use std::future::Future;
use std::time::Duration;

/// The names `restart` takes: runners, `local:<name>` or `runner` for every runner.
pub fn runner_names_only(names: &[String]) -> Result<(), String> {
    if names.is_empty() {
        return Err("name the runners to restart, or `runner` for every runner".into());
    }
    match names.iter().find(|n| matches!(n.as_str(), "hub" | "broker" | "all")) {
        Some(role) => Err(format!(
            "restart takes runners only, not `{role}`: stop and start a hub or a broker with `down` and `up`"
        )),
        None => Ok(()),
    }
}

/// The names of `restart` split by how each runner is started again.
#[derive(Default)]
struct Kinds {
    plain: Vec<String>,
    drain: Vec<String>,
    services: Vec<String>,
    running_services: Vec<ServiceRunner>,
    refused: bool,
}

async fn kinds(roles: &dyn Roles, runners: Vec<String>) -> Kinds {
    let mut out = Kinds::default();
    for name in runners {
        let Some(state) = roles.runner_service(&name).await else {
            out.plain.push(name.clone());
            out.drain.push(name);
            continue;
        };
        if state == Some(false) {
            out.services.push(name);
        } else if state.is_none() || roles.runner_channel(&name).await.is_err() {
            let os = Os::current();
            let service = service_name(os, &name);
            roles.say_err(&format!(
                "runner {name}: the state of the OS service {service} cannot be read, nothing was stopped; run: {}",
                named_restart_command(os, &service)
            ));
            out.refused = true;
        } else {
            out.running_services.push(ServiceRunner {
                pid: roles.runner_service_pid(&name).await,
                name: name.clone(),
            });
            out.services.push(name.clone());
            out.drain.push(name);
        }
    }
    out
}

fn say_needs_rights(roles: &dyn Roles, names: &[String]) {
    let os = Os::current();
    for name in names {
        let service = service_name(os, name);
        roles.say_err(&format!(
            "runner {name}: installed as the OS service {service}; restart needs administrator rights, nothing was stopped; run: {}",
            named_restart_command(os, &service)
        ));
    }
}

/// `restart` of the runners `names` through `roles`: a drain that waits for the runners to
/// exit, without a time limit unless `wait_timeout` is given, then the start of the same
/// runners. A runner installed as an OS service is started by the service manager, with rights
/// agreed on `console` before anything stops; the others are started by `start`, which is
/// `up` of the names given to it.
pub async fn restart_on<F, Fut>(
    layout: &Layout,
    roles: &dyn Roles,
    names: Vec<String>,
    wait_timeout: Option<Duration>,
    console: &mut Console<'_>,
    start: F,
) -> Result<i32, String>
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: Future<Output = Result<i32, String>>,
{
    runner_names_only(&names)?;
    let runners: Vec<String> = down_cmd::down_targets(layout, &down_cmd::normalized(names.clone()))
        .into_iter()
        .filter_map(|t| match t {
            Target::Runner(name) => Some(name),
            _ => None,
        })
        .collect();
    let kinds = kinds(roles, runners).await;
    if kinds.refused {
        return Ok(1);
    }
    let services = kinds.services;
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    let mut helper = None;
    if !services.is_empty() {
        if !roles.agree_rights(&[RESTART_SERVICE_AGAIN], false, console) {
            say_needs_rights(roles, &services);
            return Ok(1);
        }
        let steps = Steps {
            runners: services.clone(),
            ..Steps::default()
        };
        match roles.start_helper(&exe, &steps).await {
            Ok(started) => helper = started,
            Err(why) => {
                roles.say_err(&format!("no administrator rights: {why}"));
                say_needs_rights(roles, &services);
                return Ok(1);
            }
        }
    }
    let mut told = Vec::new();
    let mut failed = Vec::new();
    for name in &kinds.drain {
        match down_cmd::drain_to_restart(layout, vec![name.clone()], roles).await {
            Ok(0) => told.push(name.clone()),
            Ok(_) => failed.push(name.clone()),
            Err(why) => {
                roles.say_err(&format!("{name}: {why}"));
                failed.push(name.clone());
            }
        }
    }
    let within = down_cmd::exit_limit(wait_timeout);
    let (left, _) = down_cmd::exits(roles, &told, &kinds.running_services, within).await;
    if !left.is_empty() {
        down_cmd::say_still_there(roles, &left, within).await;
        for service in &kinds.running_services {
            if left.contains(&service.name) {
                roles.say_err(&draining_line(Os::current(), &service.name));
            }
        }
        failed.extend(left);
    }
    let wanted: Vec<String> = services
        .iter()
        .filter(|n| !failed.contains(n))
        .cloned()
        .collect();
    let started = match &mut helper {
        _ if wanted.is_empty() => Vec::new(),
        Some(helper) => {
            let left_out: Vec<String> = services
                .iter()
                .filter(|n| !wanted.contains(n))
                .cloned()
                .collect();
            let ran = match helper.skip_runners(&left_out) {
                Ok(()) => helper.run(Phase::Runners).await.map(|_| ()),
                Err(why) => Err(why),
            };
            match ran {
                Ok(()) => wanted.clone(),
                Err(why) => {
                    roles.say_err(&format!("runner services not started: {why}"));
                    Vec::new()
                }
            }
        }
        None => roles.start_runner_services_again(&wanted, &exe).await,
    };
    if let Some(helper) = helper {
        helper.close().await;
    }
    let mut code = i32::from(!failed.is_empty());
    for name in wanted.iter().filter(|n| !started.contains(n)) {
        roles.say_err(&unreachable_line(
            Os::current(),
            name,
            Some(false),
            "restart",
        ));
        code = 1;
    }
    let plain: Vec<String> = kinds
        .plain
        .into_iter()
        .filter(|n| !failed.contains(n))
        .collect();
    let up = match (services.is_empty() && failed.is_empty(), plain.is_empty()) {
        (true, _) => Some(start(names).await),
        (false, false) => Some(start(plain).await),
        (false, true) => None,
    };
    let deadline = tokio::time::Instant::now() + SERVICES_WITHIN;
    for name in &started {
        let _step = roles.step(Ticker::new(format!("waiting for {name} to report")));
        let within = deadline.saturating_duration_since(tokio::time::Instant::now());
        if !roles.runner_reported(name, within).await {
            let service = service_name(Os::current(), name);
            roles.say_err(&format!(
                "runner {name}: OS service {service} started but the runner has not reported to the broker; see: localrunner status"
            ));
            code = 1;
        }
    }
    match up {
        Some(up) => Ok(code.max(up?)),
        None => Ok(code),
    }
}

/// `restart names [--wait-timeout T]`: [`restart_on`] over the local channels, with `up`.
pub async fn restart(
    layout: &Layout,
    names: Vec<String>,
    wait_timeout: Option<Duration>,
    no_elevate: bool,
    elevated_child: bool,
) -> Result<i32, String> {
    let principal = lr_net::current_os_principal().map_err(|e| e.to_string())?;
    let roles = IpcRoles {
        no_elevate,
        elevated_child,
        services: true,
        command: "restart",
        ..down_cmd::down_roles(layout, principal)
    };
    let mut stdio = Stdio::new();
    let mut console = stdio.console();
    restart_on(layout, &roles, names, wait_timeout, &mut console, |names| {
        up_cmd::up(layout, names)
    })
    .await
}
