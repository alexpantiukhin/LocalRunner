//! What the profiles tab of the dashboard shows and changes: the projects the hub has seen or
//! holds values for, their profiles with the values in force and the blocks of their commands.

use crate::commands::profile_cmd::{hub_fits_awaiting, Awaiting, Shape};
use crate::commands::profile_summary::ProfileFits;
use crate::ipc_client::IpcClient;
use crate::layer_store;
use crate::paths::Layout;
use crate::profile_card::{described, requested};
use crate::profiles_view::{layer_rows, rows, Fits, ProfileRow};
use lr_abstractions::{DataError, ProfileEdit};
use lr_core::{
    command_rows, parse_layer_file, same_project, Amount, CommandRow, LayerFile, Profile,
    ProfileFile, ResourceLayer, SeenProject,
};
use lr_proto::{CardRow, CliReply, CliRequest};
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
struct Project {
    project: String,
    #[serde(skip)]
    folders: Vec<PathBuf>,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    profile: ProfileRow,
    description: Vec<CardRow>,
    requested: Vec<CardRow>,
    commands: Vec<CommandRow>,
}

#[derive(Serialize, Default)]
struct Page {
    projects: Vec<Project>,
    project: Option<String>,
    root: Option<String>,
    caption: Option<String>,
    forget: Option<String>,
    file: Option<String>,
    rows: Vec<Row>,
    orphans: Vec<String>,
    error: Option<String>,
}

fn has_profiles(root: &Path) -> bool {
    root.join(".localrunner").join("profiles.toml").is_file()
}

/// The projects in the order shown: the seen ones, the newest first, then the ones only a layer
/// file names; each with the folders it was seen in, the newest first.
fn projects(seen: Vec<SeenProject>, layered: Vec<String>) -> Vec<Project> {
    let named = seen
        .into_iter()
        .map(|s| (s.project, PathBuf::from(s.root)))
        .chain(layered.into_iter().map(|p| {
            let folder = PathBuf::from(&p);
            (p, folder)
        }));
    let mut out: Vec<Project> = Vec::new();
    for (project, folder) in named {
        match out.iter_mut().find(|p| same_project(&p.project, &project)) {
            Some(found) => found.folders.push(folder),
            None => out.push(Project {
                project,
                folders: vec![folder],
            }),
        }
    }
    out
}

/// The folder the profiles of a project are read from.
struct Source {
    folder: PathBuf,
    /// Whether it is the main folder of a repository.
    main: bool,
    /// Whether it has a profiles file.
    profiles: bool,
}

impl Source {
    /// The main folder of the newest of `folders` that still has profiles, else of the newest
    /// that is still there. A folder outside git stands for itself.
    fn of(folders: &[PathBuf]) -> Option<Source> {
        let mut bare = None;
        for seen in folders.iter().filter(|f| f.is_absolute() && f.is_dir()) {
            let (folder, main) =
                crate::facts::main_folder(seen).unwrap_or_else(|| (seen.clone(), false));
            let profiles = has_profiles(&folder);
            let source = Source {
                folder,
                main,
                profiles,
            };
            if profiles {
                return Some(source);
            }
            bare = bare.or(Some(source));
        }
        bare
    }

    fn caption(source: Option<&Source>) -> String {
        let Some(s) = source else {
            return "The folder of the project is not there: values of the hub only".to_string();
        };
        let folder = s.folder.display();
        let place = match s.main {
            true => format!("the main folder: {folder} (worktrees are not shown)"),
            false => format!("the folder: {folder}"),
        };
        match s.profiles {
            true => format!("Profiles are read from {place}"),
            false => {
                format!("No .localrunner/profiles.toml in {place}; values of the hub only")
            }
        }
    }
}

/// The project to show, by its place in `list`, and where its profiles are: the `wanted` one,
/// else the first that has profiles, else the first.
fn chosen(
    list: &[Project],
    wanted: Option<&str>,
) -> Result<Option<(usize, Option<Source>)>, DataError> {
    if let Some(wanted) = wanted {
        let at = list
            .iter()
            .position(|p| same_project(&p.project, wanted))
            .ok_or(DataError::NotFound)?;
        return Ok(Some((at, Source::of(&list[at].folders))));
    }
    let mut first = None;
    for (at, project) in list.iter().enumerate() {
        let source = Source::of(&project.folders);
        if source.as_ref().is_some_and(|s| s.profiles) {
            return Ok(Some((at, source)));
        }
        first = first.or(Some((at, source)));
    }
    Ok(first)
}

fn unknown(reason: impl Into<String>) -> Fits {
    Fits {
        ok: None,
        runners: Vec::new(),
        reason: Some(reason.into()),
    }
}

fn verdict(found: Option<&ProfileFits>) -> Fits {
    let Some(found) = found else {
        return unknown("not checked");
    };
    if let Some(e) = &found.error {
        return unknown(e.clone());
    }
    let (mut runners, mut reasons) = (Vec::new(), Vec::new());
    for b in found.brokers.iter().flatten() {
        for f in b.fits.iter().filter(|f| !f.unmanaged) {
            let name = format!("{}/{}", b.broker, f.runner);
            match f.fits {
                true => runners.push(name),
                false => reasons.push(format!("{name}: {}", f.reasons.join("; "))),
            }
        }
    }
    if !runners.is_empty() {
        return Fits {
            ok: Some(true),
            runners,
            reason: None,
        };
    }
    if reasons.is_empty() {
        return unknown(match found.problems.is_empty() {
            true => "no broker knows a runner".to_string(),
            false => found.problems.join("; "),
        });
    }
    Fits {
        ok: Some(false),
        runners,
        reason: Some(reasons.join("\n")),
    }
}

async fn fits(
    client: &IpcClient,
    profiles: &[Profile],
    listed: &[ProfileRow],
    awaiting: Awaiting<'_>,
) -> Result<Vec<ProfileFits>, String> {
    let shape = Shape {
        formulas: listed.iter().map(formulas_of).collect(),
        ..Shape::default()
    };
    hub_fits_awaiting(client, profiles, &shape, awaiting).await
}

fn formulas_of(row: &ProfileRow) -> (String, ResourceLayer) {
    let amount = |formula: &Option<String>| formula.clone().map(Amount::Formula);
    let values = ResourceLayer {
        timeout_s: amount(&row.timeout_s.formula),
        cpu: amount(&row.cpu.formula),
        ..ResourceLayer::default()
    };
    (row.name.clone(), values)
}

fn layered_projects(files: &[(String, String)]) -> (Vec<String>, Vec<String>) {
    let (mut projects, mut errors) = (Vec::new(), Vec::new());
    for (file, text) in files {
        match parse_layer_file(file, text) {
            Ok(layer) => projects.push(layer.project),
            Err(e) => errors.push(e.to_string()),
        }
    }
    (projects, errors)
}

/// Fills in the runners that suit each row; `profiles` carry the values of the hub already. It
/// waits for every broker the hub waits for.
pub async fn judge(
    client: Result<&IpcClient, &str>,
    profiles: &[Profile],
    listed: &mut [ProfileRow],
    awaiting: Awaiting<'_>,
) {
    let found = match client {
        Ok(client) => fits(client, profiles, listed, awaiting).await,
        Err(e) => Err(e.to_string()),
    };
    for row in listed {
        row.fits = Some(match &found {
            Ok(list) => verdict(list.iter().find(|f| f.profile == row.name)),
            Err(e) => unknown(e.clone()),
        });
    }
}

fn unavailable(e: impl ToString) -> DataError {
    DataError::Unavailable(e.to_string())
}

/// The projects of the hub and the one asked for.
struct Found {
    dir: PathBuf,
    listed: Vec<Project>,
    picked: Option<(usize, Option<Source>)>,
    errors: Vec<String>,
}

async fn find(
    layout: &Layout,
    client: &IpcClient,
    wanted: Option<String>,
) -> Result<Found, DataError> {
    let seen = match client
        .call::<_, CliReply>(&CliRequest::Projects)
        .await
        .map_err(unavailable)?
    {
        CliReply::Projects { projects } => projects,
        CliReply::Error(e) => return Err(unavailable(e.message)),
        other => return Err(unavailable(format!("unexpected answer: {other:?}"))),
    };
    let dir = layer_store::profiles_dir(layout).map_err(unavailable)?;
    let files = layer_store::files(&dir).map_err(unavailable)?;
    let (layered, errors) = layered_projects(&files);
    let listed = projects(seen, layered);
    let (listed, picked) = tokio::task::spawn_blocking(move || {
        let picked = chosen(&listed, wanted.as_deref());
        (listed, picked)
    })
    .await
    .map_err(unavailable)?;
    Ok(Found {
        dir,
        listed,
        picked: picked?,
        errors,
    })
}

fn parsed_in(root: &Path) -> Result<ProfileFile, String> {
    let file = root.join(".localrunner").join("profiles.toml");
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    lr_core::parse_profile_file(&text).map_err(|e| e.to_string())
}

fn values_of(layer: Option<&LayerFile>, profile: &str) -> ResourceLayer {
    layer
        .and_then(|l| l.profiles.get(profile))
        .cloned()
        .unwrap_or_default()
}

fn with_values(mut profile: Profile, layer: Option<&LayerFile>) -> Profile {
    if let Some(values) = layer.and_then(|l| l.profiles.get(&profile.name)) {
        lr_core::apply_layer(&mut profile, values);
    }
    profile
}

/// The profile `name` of `project` as the page shows it: of the main folder, with the values of
/// the hub, and those values, which may be formulas.
pub async fn profile_of(
    layout: &Layout,
    client: &IpcClient,
    project: &str,
    name: &str,
) -> Result<(Profile, ResourceLayer), DataError> {
    let found = find(layout, client, Some(project.to_string())).await?;
    let source = found.picked.and_then(|(_, source)| source);
    let source = source.filter(|s| s.profiles).ok_or_else(|| {
        DataError::Refused("the profiles file of the project is not there".into())
    })?;
    let file = parsed_in(&source.folder).map_err(DataError::Refused)?;
    if let Some(broken) = file.broken.iter().find(|b| b.name == name) {
        return Err(DataError::Refused(broken.error.to_string()));
    }
    let profile = file.profiles.into_iter().find(|p| p.name == name);
    let profile = profile.ok_or(DataError::NotFound)?;
    let layer = layer_store::layer_of(&found.dir, project).map_err(DataError::Refused)?;
    let layer = layer.as_ref().map(|(_, l)| l);
    let values = values_of(layer, name);
    Ok((with_values(profile, layer), values))
}

/// The page of `wanted`, or of the first project with profiles when none is asked for. The
/// profiles are those of the main folder of the repository, never of a worktree.
pub async fn page(
    layout: &Layout,
    client: &IpcClient,
    wanted: Option<String>,
) -> Result<serde_json::Value, DataError> {
    let Found {
        dir,
        listed,
        picked,
        mut errors,
    } = find(layout, client, wanted).await?;
    let mut out = Page::default();
    if let Some((at, source)) = picked {
        out.project = Some(listed[at].project.clone());
        out.caption = Some(Source::caption(source.as_ref()));
        out.root = source
            .filter(|s| s.profiles)
            .map(|s| s.folder.display().to_string());
    }
    out.projects = listed;
    if let Some(project) = out.project.clone() {
        let layer = match layer_store::layer_of(&dir, &project) {
            Ok(layer) => layer,
            Err(e) => {
                errors.push(e);
                None
            }
        };
        out.forget = Some(match layer_store::project_values(&dir, &project) {
            Ok(held) => crate::project_forget::question(&project, &held),
            Err(e) => {
                format!("Project {project} cannot be removed while a file of hub values cannot be read: {e}")
            }
        });
        out.file = layer.as_ref().map(|(file, _)| file.clone());
        let layer = layer.map(|(_, layer)| layer);
        let parsed = out
            .root
            .as_ref()
            .and_then(|root| parsed_in(Path::new(root)).map_err(|e| errors.push(e)).ok());
        let shown = |profile: ProfileRow, of: Option<&Profile>| Row {
            description: described(&project, of),
            requested: requested(&profile, of),
            commands: of.map_or_else(Vec::new, command_rows),
            profile,
        };
        match parsed {
            Some(parsed) => {
                let listed = rows(&parsed, layer.as_ref());
                let known: Vec<String> = listed.iter().map(|r| r.name.clone()).collect();
                out.orphans = layer
                    .as_ref()
                    .map_or_else(Vec::new, |l| layer_store::orphans(l, &known));
                let profiles: Vec<Profile> = parsed
                    .profiles
                    .into_iter()
                    .map(|p| with_values(p, layer.as_ref()))
                    .collect();
                out.rows = listed
                    .into_iter()
                    .map(|row| {
                        let of = profiles.iter().find(|p| p.name == row.name);
                        shown(row, of)
                    })
                    .collect();
            }
            None => {
                let listed = layer.as_ref().map_or_else(Vec::new, layer_rows);
                out.rows = listed.into_iter().map(|row| shown(row, None)).collect();
            }
        }
    }
    out.error = (!errors.is_empty()).then(|| errors.join("\n"));
    serde_json::to_value(out).map_err(unavailable)
}

/// Writes one value into the layer file of the project, or removes it.
pub fn edit(layout: &Layout, edit: &ProfileEdit) -> Result<(), DataError> {
    let dir = layer_store::profiles_dir(layout).map_err(DataError::Unavailable)?;
    let written = match &edit.value {
        Some(value) => {
            let mut values = ResourceLayer::default();
            let amount = |key| layer_store::parse_amount(key, value).map_err(DataError::Refused);
            let megabytes = || match value.trim().parse::<u64>() {
                Ok(n) if n > 0 => Ok(n),
                _ => Err(DataError::Refused(format!("{value} is not a number of MB"))),
            };
            match edit.key.as_str() {
                "timeout_s" => values.timeout_s = Some(amount("timeout")?),
                "mem_mb" => values.mem_mb = Some(megabytes()?),
                "cpu" => values.cpu = Some(amount("cpu")?),
                "disk_mb" => values.disk_mb = Some(megabytes()?),
                other => return Err(DataError::Refused(format!("unknown value {other}"))),
            }
            layer_store::set_values(&dir, &edit.project, &edit.profile, &values)
        }
        None => layer_store::unset_values(
            &dir,
            &edit.project,
            &edit.profile,
            std::slice::from_ref(&edit.key),
        ),
    };
    written.map(|_| ()).map_err(DataError::Refused)
}
