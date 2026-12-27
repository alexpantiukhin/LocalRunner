//! Which version of each program a job gets, and the `PATH` that gives it.

use crate::settings::RunnerSettings;
use lr_core::{choose, Constraint, MismatchReason, Program, ProgramReq, Version};
use std::path::{Path, PathBuf};

fn executable_names(name: &str) -> Vec<String> {
    if cfg!(windows) && Path::new(name).extension().is_none() {
        let exts = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into());
        exts.split(';')
            .filter(|e| !e.is_empty())
            .map(|e| format!("{name}{}", e.to_ascii_lowercase()))
            .collect()
    } else {
        vec![name.to_string()]
    }
}

/// Where `name` would be found in `search` (a `PATH` value).
pub fn find_in_path(name: &str, search: &str) -> Option<PathBuf> {
    std::env::split_paths(search)
        .flat_map(|dir| executable_names(name).into_iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(a) == lower(b)
    } else {
        a == b
    }
}

fn by_program(programs: &[Program]) -> Vec<(Vec<&str>, Vec<ProgramReq>)> {
    let mut out: Vec<(Vec<&str>, Vec<ProgramReq>)> = Vec::new();
    for program in programs {
        let text = program.name.as_str();
        let req = ProgramReq::parse(text).unwrap_or_else(|_| ProgramReq {
            name: text.to_string(),
            constraint: Constraint::Any,
        });
        match out.iter_mut().find(|(_, r)| r[0].name == req.name) {
            Some((texts, reqs)) => {
                texts.push(text);
                reqs.push(req);
            }
            None => out.push((vec![text], vec![req])),
        }
    }
    out
}

/// The `PATH` of a job asking for `programs`: the directories of the chosen entries that have a
/// path and a version, in the order asked, before `[env] path`; `None` when there are none.
/// The error says why the job cannot get what it asks for.
pub(crate) fn job_path(
    settings: &RunnerSettings,
    programs: &[Program],
) -> Result<Option<String>, String> {
    let mut chosen: Vec<(String, &Path)> = Vec::new();
    for (texts, reqs) in by_program(programs) {
        let name = &reqs[0].name;
        let present = settings.programs.contains(name);
        let entries = settings.program_entries.get(name);
        let declared: Vec<&str> = entries
            .into_iter()
            .flatten()
            .filter_map(|e| e.version.as_deref())
            .collect();
        let versions: Vec<Version> = declared.iter().filter_map(|v| Version::parse(v)).collect();
        let unconstrained = reqs.iter().all(|r| r.constraint == Constraint::Any);
        let picked = choose(&reqs, &versions).filter(|_| present || unconstrained);
        let Some(index) = picked else {
            return Err(MismatchReason::Program {
                name: texts.join(", "),
                versions: present.then(|| declared.iter().map(|v| v.to_string()).collect()),
            }
            .to_string());
        };
        if let Some(entry) = entries.and_then(|e| e.get(index)) {
            if let (Some(path), Some(_)) = (&entry.path, &entry.version) {
                chosen.push((name.clone(), path));
            }
        }
    }
    if chosen.is_empty() {
        return Ok(None);
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in chosen.iter().filter_map(|(_, p)| p.parent()) {
        if !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.to_path_buf());
        }
    }
    dirs.extend(std::env::split_paths(
        settings.path.as_deref().unwrap_or_default(),
    ));
    let path = std::env::join_paths(dirs)
        .map_err(|e| format!("the PATH of the job cannot be built: {e}"))?
        .to_string_lossy()
        .into_owned();
    for (name, wanted) in &chosen {
        match find_in_path(name, &path) {
            Some(found) if same_path(&found, wanted) => {}
            Some(found) => {
                return Err(format!(
                    "program {name}: the PATH of the job finds {} before the chosen {}",
                    found.display(),
                    wanted.display()
                ))
            }
            None => {
                return Err(format!(
                    "program {name}: the chosen {} is not found by name in the PATH of the job",
                    wanted.display()
                ))
            }
        }
    }
    Ok(Some(path))
}

/// Replaces the `PATH` of a job's environment when the job has one of its own.
pub(crate) fn apply_job_path(env: &mut Vec<(String, String)>, path: Option<&str>) {
    if let Some(path) = path {
        env.retain(|(n, _)| n != "PATH");
        env.push(("PATH".to_string(), path.to_string()));
    }
}

/// The `PATHEXT` a job with the environment `env` sees: its own, else the runner's.
fn pathext_of(_env: &[(String, String)]) -> String {
    String::new()
}

fn with_extensions(name: &str, _pathext: &str) -> Vec<String> {
    vec![name.to_string()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pathext_of_the_job_environment_wins() {
        let env = [("PathExt".to_string(), ".LRX;.CMD".to_string())];
        assert_eq!(pathext_of(&env), ".LRX;.CMD");
    }

    #[test]
    fn a_name_is_tried_with_each_extension_of_the_list() {
        assert_eq!(
            with_extensions("tool", ".LRX;;.CMD"),
            ["tool.lrx", "tool.cmd"]
        );
    }
}
