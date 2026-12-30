//! The control channel of a runner of this installation, also of one that runs as an OS service
//! under another account: who may open it and how a command of the user reaches it.

use crate::commands::admin_cmd::access_denied;
use crate::ipc_client::{protocol_refusal, IpcClient};
use crate::os_service::{runner_service, state::ask_manager, Os};
use crate::paths::Layout;
use lr_net::{IpcAccess, ServerIdentity};
use lr_proto::{ControlReply, IpcChannel, RunnerControl};
use std::future::Future;
use std::time::Duration;

/// Who may open the control channel of a runner whose service names `owner` as the user it was
/// installed for (`None`: a runner of the user itself): that user besides the account of the
/// service. `resolve` gives the id of an account. An owner it does not know is not admitted, and
/// the second value says so.
pub fn control_access(
    owner: Option<&str>,
    resolve: impl FnOnce(&str) -> Result<String, String>,
) -> (IpcAccess, Option<String>) {
    match owner.map(|user| (user, resolve(user))) {
        None => (IpcAccess::OwnerOnly, None),
        Some((_, Ok(id))) => (IpcAccess::OwnerAnd(id), None),
        Some((user, Err(why))) => (
            IpcAccess::OwnerOnly,
            Some(format!(
                "the account {user} is not known ({why}), so its control channel admits only the account of the service and `upgrade` cannot ask it for its job"
            )),
        ),
    }
}

/// The account the OS service of runner `name` runs under, as its channel is named after it.
pub async fn service_account(name: &str) -> Option<String> {
    let name = name.to_string();
    ask_manager(None, move || {
        runner_service::service_principal(Os::current(), &name)
    })
    .await
}

/// Opens the control channel of runner `name` of OS principal `principal`; when nothing answers
/// there, the one of its OS service, whose account `service` tells. That channel is trusted only
/// when it belongs to that very account.
pub async fn connect(
    layout: &Layout,
    principal: &str,
    service: impl Future<Output = Option<String>>,
    name: &str,
) -> Result<IpcClient, String> {
    let own = IpcClient::connect(
        &layout.runner_ipc(principal, name),
        IpcChannel::RunnerControl,
    )
    .await;
    let nobody_there =
        |e: &str| !protocol_refusal(e) && !access_denied(e) && !e.contains("untrusted_server");
    match own {
        Err(e) if nobody_there(&e) => match service.await {
            Some(account) if account != principal => {
                IpcClient::connect_to(
                    &layout.runner_ipc(&account, name),
                    IpcChannel::RunnerControl,
                    ServerIdentity::principal(account),
                )
                .await
            }
            _ => Err(e),
        },
        own => own,
    }
}

/// How long a runner may take to answer a status request before it counts as not asked.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

/// Asks the runner behind `opened` for its status: only a status in answer counts, anything
/// else is the reason why it could not be asked.
pub async fn asked(opened: Result<IpcClient, String>) -> Result<(), String> {
    let c = opened.map_err(|e| unasked_reason(&e))?;
    let reply = tokio::time::timeout(
        ANSWER_WITHIN,
        c.call::<_, ControlReply>(&RunnerControl::Status),
    )
    .await;
    c.close().await;
    match reply {
        Ok(Ok(ControlReply::Link { .. })) => Ok(()),
        Ok(Ok(ControlReply::Failed { message })) => {
            Err(format!("it refused the status request ({message})"))
        }
        Ok(Ok(_)) => Err("it gave an unexpected answer to the status request".into()),
        Ok(Err(e)) => Err(format!("it did not answer the status request ({e})")),
        Err(_) => Err("it did not answer the status request in time".into()),
    }
}

/// What runner `name` answers to a status request on its own channel or on that of its service.
pub async fn status(layout: &Layout, principal: &str, name: &str) -> Option<ControlReply> {
    let c = connect(layout, principal, service_account(name), name)
        .await
        .ok()?;
    let reply = c.call::<_, ControlReply>(&RunnerControl::Status).await;
    c.close().await;
    reply.ok()
}

/// Why a runner whose channel failed to open with `error` cannot be asked, for the user.
pub fn unasked_reason(error: &str) -> String {
    let why = if protocol_refusal(error) {
        "it answers on another protocol version"
    } else if access_denied(error) || error.contains("untrusted_server") {
        "its control channel does not admit this user (a service started by an older version, or installed by another user)"
    } else {
        "its control channel did not answer"
    };
    format!("{why} ({error})")
}
