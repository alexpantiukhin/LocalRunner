//! Forgetting a project: the hub drops it from its list and its hub values are deleted. The
//! `profile forget` command and the profiles tab of the dashboard do it the same way.

use crate::commands::confirm::{proceed, Console, Strength};
use crate::ipc_client::IpcClient;
use crate::layer_store::{self, ProjectValues};
use crate::paths::Layout;
use lr_core::{parse_layer_file, same_project, SeenProject};
use lr_proto::{CliReply, CliRequest};
use std::path::Path;

const OLD_HUB: &str = "the running hub is older than this binary and cannot forget a project; nothing was removed: restart the hub from this binary (localrunner down hub, then localrunner up hub) and repeat";

/// The answer of the hub to `req`. An older hub skips a request it does not know without a word,
/// so a request every hub answers follows it: its answer coming first says that `req` was skipped.
async fn ask(client: &IpcClient, req: &CliRequest) -> Result<CliReply, String> {
    client.send(req).await?;
    client.send(&CliRequest::Brokers).await?;
    let reply = client.recv::<CliReply>().await?;
    if matches!(reply, CliReply::Brokers { .. }) {
        return Err(OLD_HUB.to_string());
    }
    client.recv::<CliReply>().await?;
    match reply {
        CliReply::Error(e) => Err(e.message),
        reply => Ok(reply),
    }
}

fn values_text(held: &ProjectValues) -> String {
    let files = held.files.join(", ");
    match (held.files.is_empty(), held.values.is_empty()) {
        (true, _) => "no hub values are set for it".to_string(),
        (false, true) => format!("its file of hub values, which sets none, is deleted: {files}"),
        (false, false) => format!(
            "its hub values are deleted: {}; file {files}",
            held.values.join(", ")
        ),
    }
}

/// What forgetting `project` does, as the confirmation says it.
pub fn question(project: &str, held: &ProjectValues) -> String {
    format!(
        "Remove project {project} from the list of the hub? In the same step, {}. The files of the project are not touched, and the project is listed again when the hub is next called from it.",
        values_text(held)
    )
}

fn folder_of(project: &str) -> Option<String> {
    let path = Path::new(project);
    if !path.is_absolute() {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some(match cfg!(windows) {
        true => name.to_lowercase(),
        false => name,
    })
}

/// The project among `known` that `name` names by its folder, as `history` prints a project
/// without `origin`; `None` when `name` is one of `known` or a path, or no folder has it. A
/// name of several folders is an error that lists them.
pub fn by_folder_name(name: &str, known: &[String]) -> Result<Option<String>, String> {
    if name.contains(['/', '\\']) || known.iter().any(|k| same_project(k, name)) {
        return Ok(None);
    }
    let wanted = match cfg!(windows) {
        true => name.to_lowercase(),
        false => name.to_string(),
    };
    let mut found: Vec<&String> = Vec::new();
    for project in known {
        if folder_of(project).as_deref() == Some(wanted.as_str())
            && !found.iter().any(|f| same_project(f, project))
        {
            found.push(project);
        }
    }
    match found.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some((*one).clone())),
        many => Err(format!(
            "several projects are in a folder named {name}; nothing was done, pass one of these paths to --project: {}",
            many.iter().map(|p| p.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The projects of `seen` and those the files of hub values in `dir` declare.
fn known_projects(dir: &Path, seen: &[SeenProject]) -> Result<Vec<String>, String> {
    let layered = layer_store::files(dir)?
        .into_iter()
        .filter_map(|(file, text)| parse_layer_file(&file, &text).ok())
        .map(|layer| layer.project);
    Ok(seen
        .iter()
        .map(|s| s.project.clone())
        .chain(layered)
        .collect())
}

/// [`by_folder_name`] among the projects the hub of `client` and the files of hub values know,
/// and `current`, the project of the current directory. Without a hub the last two count.
pub async fn named_by_folder(
    layout: &Layout,
    client: Option<&IpcClient>,
    current: &str,
    name: &str,
) -> Result<Option<String>, String> {
    let seen = match client {
        Some(client) => projects_of(client).await?,
        None => Vec::new(),
    };
    let dir = layer_store::profiles_dir(layout)?;
    let mut known = known_projects(&dir, &seen)?;
    known.push(current.to_string());
    by_folder_name(name, &known)
}

async fn projects_of(client: &IpcClient) -> Result<Vec<SeenProject>, String> {
    match ask(client, &CliRequest::Projects).await? {
        CliReply::Projects { projects } => Ok(projects),
        other => Err(format!("unexpected answer from the hub: {other:?}")),
    }
}

/// Makes the hub forget `project` and deletes the files with its hub values. The files are set
/// aside before the hub is asked, so a file that cannot be removed or read, or a hub that cannot
/// do it, leaves everything as it was and the command can be repeated. A file that cannot be
/// deleted after the hub did it is an error that says which files are deleted and which are not.
pub async fn forget(
    layout: &Layout,
    client: &IpcClient,
    project: &str,
) -> Result<ProjectValues, String> {
    let dir = layer_store::profiles_dir(layout)?;
    let aside = layer_store::set_aside(&dir, project).map_err(|e| {
        format!("the hub values of {project} cannot be removed, nothing was changed: {e}")
    })?;
    let req = CliRequest::ForgetProject {
        project: project.to_string(),
    };
    match ask(client, &req).await? {
        CliReply::Forgotten => {}
        other => return Err(format!("unexpected answer from the hub: {other:?}")),
    }
    aside.delete().map_err(|e| {
        format!("the hub dropped {project} from its list, but not every file with its hub values could be deleted; {e}")
    })
}

/// `profile forget`: asks, naming the project, its hub values and their file, then forgets it.
/// `names` are the ways the project may be known, the one as given first.
pub async fn forget_asked(
    layout: &Layout,
    client: &IpcClient,
    names: &[String],
    yes: bool,
    console: &mut Console<'_>,
) -> Result<i32, String> {
    let seen = projects_of(client).await?;
    let dir = layer_store::profiles_dir(layout)?;
    let mut names = names.to_vec();
    if let Some(first) = names.first() {
        let known = known_projects(&dir, &seen)?;
        if let Some(project) = by_folder_name(first, &known)? {
            names.insert(0, project);
        }
    }
    let mut found = None;
    for name in &names {
        let held = layer_store::project_values(&dir, name)?;
        let listed = seen.iter().find(|s| same_project(&s.project, name));
        if listed.is_some() || !held.files.is_empty() {
            let project = listed.map_or_else(|| name.clone(), |s| s.project.clone());
            found = Some((project, held));
            break;
        }
    }
    let Some((project, held)) = found else {
        return Err(format!(
            "the hub does not know project {}",
            names.first().map_or("", String::as_str)
        ));
    };
    let action = format!(
        "profile forget removes project {project} from the list of the hub, and {}",
        values_text(&held)
    );
    let question = question(&project, &held);
    if !proceed(&action, &question, Strength::Destructive, yes, console)? {
        return Ok(1);
    }
    let held = forget(layout, client, &project).await?;
    let _ = writeln!(
        console.out,
        "project {project} is removed from the list of the hub; {}",
        values_text(&held)
    );
    Ok(0)
}
