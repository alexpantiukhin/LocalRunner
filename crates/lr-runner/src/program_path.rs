//! Which version of each program a job gets, and the `PATH` that gives it.

use crate::settings::RunnerSettings;
use lr_core::{choose, Constraint, MismatchReason, Program, ProgramReq, Version};
use std::path::{Path, PathBuf};

/// The `PATHEXT` a job with the environment `env` sees: its own, else the runner's.
fn pathext_of(env: &[(String, String)]) -> String {
    env.iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("PATHEXT"))
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATHEXT").ok())
        .unwrap_or_else(|| ".EXE;.CMD;.BAT;.COM".into())
}

fn with_extensions(name: &str, pathext: &str) -> Vec<String> {
    pathext
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| format!("{name}{}", e.to_ascii_lowercase()))
        .collect()
}

/// The file names Windows tries for `name`.
fn windows_names(name: &str, pathext: &str) -> Vec<String> {
    if Path::new(name).extension().is_none() {
        with_extensions(name, pathext)
    } else {
        vec![name.to_string()]
    }
}

/// Where `name` would be found in `search` (a `PATH` value).
pub fn find_in_path(name: &str, search: &str) -> Option<PathBuf> {
    find_in_job_path(name, search, &[])
}

/// [`find_in_path`] as a job with the environment `env` finds it: on Windows with its `PATHEXT`.
pub fn find_in_job_path(name: &str, search: &str, env: &[(String, String)]) -> Option<PathBuf> {
    let names = if cfg!(windows) {
        windows_names(name, &pathext_of(env))
    } else {
        vec![name.to_string()]
    };
    std::env::split_paths(search)
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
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
/// A chosen version without a path stays the file `[env] path` gives. The error says why the job cannot get what it asks for.
pub(crate) fn job_path(
    settings: &RunnerSettings,
    programs: &[Program],
) -> Result<Option<String>, String> {
    let mut chosen: Vec<(String, &Path)> = Vec::new();
    let mut pathless: Vec<String> = Vec::new();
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
        let picked = choose(&reqs, &versions).filter(|_| present);
        let Some(index) = picked else {
            return Err(MismatchReason::Program {
                name: texts.join(", "),
                versions: present.then(|| declared.iter().map(|v| v.to_string()).collect()),
            }
            .to_string());
        };
        if let Some(entry) = entries.and_then(|e| e.get(index)) {
            match (&entry.path, &entry.version) {
                (Some(path), Some(_)) => chosen.push((name.clone(), path)),
                (None, Some(_)) => pathless.push(name.clone()),
                _ => {}
            }
        }
    }
    if chosen.is_empty() {
        return Ok(None);
    }
    let env = settings.base_env();
    let base = settings.path.as_deref().unwrap_or_default();
    let mut expected: Vec<(String, PathBuf)> = pathless
        .into_iter()
        .filter_map(|name| {
            let found = find_in_job_path(&name, base, &env)?;
            Some((name, found))
        })
        .collect();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in chosen.iter().filter_map(|(_, p)| p.parent()) {
        if !dirs.iter().any(|d| d == dir) {
            dirs.push(dir.to_path_buf());
        }
    }
    dirs.extend(std::env::split_paths(base));
    let path = std::env::join_paths(dirs)
        .map_err(|e| format!("the PATH of the job cannot be built: {e}"))?
        .to_string_lossy()
        .into_owned();
    expected.extend(chosen.into_iter().map(|(n, p)| (n, p.to_path_buf())));
    for (name, wanted) in &expected {
        match find_in_job_path(name, &path, &env) {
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

    #[test]
    fn a_dot_in_a_name_is_an_extension_only_when_pathext_lists_it() {
        assert_eq!(windows_names("tool.v2", ".EXE"), ["tool.v2.exe"]);
        assert_eq!(windows_names("tool.Exe", ".CMD;.EXE"), ["tool.Exe"]);
        assert_eq!(windows_names("tool", ".EXE"), ["tool.exe"]);
    }
}
