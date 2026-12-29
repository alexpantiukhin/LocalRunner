//! What the profiles tab of the dashboard shows and changes: the projects the hub has seen or
//! holds values for, their profiles with the values in force and the runners that suit each.

use crate::commands::profile_cmd::{hub_fits_awaiting, Awaiting, Shape};
use crate::commands::profile_summary::ProfileFits;
use crate::commands::slow::Step;
use crate::ipc_client::IpcClient;
use crate::layer_store;
use crate::paths::Layout;
use crate::profiles_view::{layer_rows, rows, Fits, ProfileRow};
use lr_abstractions::{DataError, ProfileEdit};
use lr_core::{parse_layer_file, same_project, Profile, ResourceLayer, SeenProject, StepSpec};
use lr_proto::{CliReply, CliRequest};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

const FITS_WITHIN: Duration = Duration::from_secs(5);

#[derive(Serialize)]
struct Project {
    project: String,
    root: Option<String>,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    profile: ProfileRow,
    steps: Vec<String>,
}

#[derive(Serialize, Default)]
struct Page {
    projects: Vec<Project>,
    project: Option<String>,
    root: Option<String>,
    file: Option<String>,
    rows: Vec<Row>,
    orphans: Vec<String>,
    error: Option<String>,
}

fn has_profiles(root: &Path) -> bool {
    root.join(".localrunner").join("profiles.toml").is_file()
}

/// The projects in the order shown: the seen ones, the newest first, then the ones only a layer
/// file names. The folder is the newest one that still has profiles.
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
        let root =
            (folder.is_absolute() && has_profiles(&folder)).then(|| folder.display().to_string());
        match out.iter_mut().find(|p| same_project(&p.project, &project)) {
            Some(found) => found.root = found.root.take().or(root),
            None => out.push(Project { project, root }),
        }
    }
    out
}

/// The steps of a profile, one line each: the common ones, then the ones of zones and variants.
fn step_lines(p: &Profile) -> Vec<String> {
    let line = |s: &StepSpec| format!("{}: {}", s.name, s.command);
    let common = p.steps.iter().filter(|_| p.common).map(line);
    let zones = p.zone_steps.iter().flat_map(|(zone, set)| {
        set.steps
            .iter()
            .map(move |s| format!("zone {zone} · {}", line(s)))
    });
    let variants = p.variants.iter().flat_map(|v| {
        v.steps
            .iter()
            .map(move |s| format!("variant {} · {}", v.name, line(s)))
    });
    common.chain(zones).chain(variants).collect()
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
    limit: Option<Duration>,
    awaiting: Awaiting<'_>,
) -> Result<Vec<ProfileFits>, String> {
    let shape = Shape {
        platform: None,
        args: Vec::new(),
        zones: None,
        run: Default::default(),
        declared: BTreeSet::new(),
    };
    let asked = hub_fits_awaiting(client, profiles, &shape, awaiting);
    let Some(limit) = limit else {
        return asked.await;
    };
    tokio::time::timeout(limit, asked)
        .await
        .map_err(|_| "the brokers did not answer in time".to_string())?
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

/// Fills in the runners that suit each row; `profiles` carry the values of the hub already.
/// Without a `limit` it waits for every broker the hub waits for.
pub async fn judge(
    client: Result<&IpcClient, &str>,
    profiles: &[Profile],
    listed: &mut [ProfileRow],
    limit: Option<Duration>,
    awaiting: Awaiting<'_>,
) {
    let found = match client {
        Ok(client) => fits(client, profiles, limit, awaiting).await,
        Err(e) => Err(e.to_string()),
    };
    for row in listed {
        row.fits = Some(match &found {
            Ok(list) => verdict(list.iter().find(|f| f.profile == row.name)),
            Err(e) => unknown(e.clone()),
        });
    }
}

/// The page of `wanted`, or of the first project with a folder when none is asked for.
pub async fn page(
    layout: &Layout,
    client: &IpcClient,
    wanted: Option<String>,
) -> Result<serde_json::Value, DataError> {
    let unavailable = |e: String| DataError::Unavailable(e);
    let seen = match client
        .call::<_, CliReply>(&CliRequest::Projects)
        .await
        .map_err(|e| unavailable(e.to_string()))?
    {
        CliReply::Projects { projects } => projects,
        CliReply::Error(e) => return Err(unavailable(e.message)),
        other => return Err(unavailable(format!("unexpected answer: {other:?}"))),
    };
    let dir = layer_store::profiles_dir(layout).map_err(unavailable)?;
    let files = layer_store::files(&dir).map_err(unavailable)?;
    let (layered, mut errors) = layered_projects(&files);
    let mut out = Page {
        projects: projects(seen, layered),
        ..Page::default()
    };
    let chosen = match &wanted {
        Some(w) => Some(
            out.projects
                .iter()
                .find(|p| same_project(&p.project, w))
                .ok_or(DataError::NotFound)?,
        ),
        None => out
            .projects
            .iter()
            .find(|p| p.root.is_some())
            .or(out.projects.first()),
    };
    if let Some(chosen) = chosen {
        out.project = Some(chosen.project.clone());
        out.root = chosen.root.clone();
    }
    if let Some(project) = out.project.clone() {
        let layer = match layer_store::layer_of(&dir, &project) {
            Ok(layer) => layer,
            Err(e) => {
                errors.push(e);
                None
            }
        };
        out.file = layer.as_ref().map(|(file, _)| file.clone());
        let layer = layer.map(|(_, layer)| layer);
        let parsed = out.root.as_ref().and_then(|root| {
            let file = Path::new(root).join(".localrunner").join("profiles.toml");
            std::fs::read_to_string(&file)
                .map_err(|e| format!("{}: {e}", file.display()))
                .and_then(|text| lr_core::parse_profile_file(&text).map_err(|e| e.to_string()))
                .map_err(|e| errors.push(e))
                .ok()
        });
        match parsed {
            Some(parsed) => {
                let mut listed = rows(&parsed, layer.as_ref());
                let known: Vec<String> = listed.iter().map(|r| r.name.clone()).collect();
                out.orphans = layer
                    .as_ref()
                    .map_or_else(Vec::new, |l| layer_store::orphans(l, &known));
                let mut profiles = parsed.profiles;
                for p in &mut profiles {
                    if let Some(values) = layer.as_ref().and_then(|l| l.profiles.get(&p.name)) {
                        lr_core::apply_layer(p, values);
                    }
                }
                let limit = Some(FITS_WITHIN);
                judge(Ok(client), &profiles, &mut listed, limit, &|_| {
                    Step::default()
                })
                .await;
                out.rows = listed
                    .into_iter()
                    .map(|profile| {
                        let steps = profiles
                            .iter()
                            .find(|p| p.name == profile.name)
                            .map_or_else(Vec::new, step_lines);
                        Row { profile, steps }
                    })
                    .collect();
            }
            None => {
                out.rows = layer
                    .as_ref()
                    .map_or_else(Vec::new, layer_rows)
                    .into_iter()
                    .map(|mut profile| {
                        profile.fits = Some(unknown("the folder of the project is not there"));
                        Row {
                            profile,
                            steps: Vec::new(),
                        }
                    })
                    .collect();
            }
        }
    }
    out.error = (!errors.is_empty()).then(|| errors.join("\n"));
    serde_json::to_value(out).map_err(|e| unavailable(e.to_string()))
}

/// Writes one value into the layer file of the project, or removes it.
pub fn edit(layout: &Layout, edit: &ProfileEdit) -> Result<(), DataError> {
    let dir = layer_store::profiles_dir(layout).map_err(DataError::Unavailable)?;
    let written = match edit.value {
        Some(value) => {
            let mut values = ResourceLayer::default();
            match edit.key.as_str() {
                "timeout_s" => values.timeout_s = Some(value),
                "mem_mb" => values.mem_mb = Some(value),
                "cpu" => values.cpu = u32::try_from(value).ok(),
                "disk_mb" => values.disk_mb = Some(value),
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
