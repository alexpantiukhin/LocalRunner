//! The hub layer files as the CLI and the dashboard read and change them.

use crate::paths::Layout;
use lr_core::{parse_layer_file, pick_layer, same_project, LayerFile, ResourceLayer};
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value};

/// The layer folder of the hub of `layout`: `profiles_dir` of `hub-policy.toml`, else the
/// default one.
pub fn profiles_dir(layout: &Layout) -> Result<PathBuf, String> {
    let path = layout.config_file("hub-policy.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let policy = lr_hub::parse_hub_policy(&text).map_err(|e| e.to_string())?;
    Ok(policy
        .profiles_dir
        .unwrap_or_else(|| layout.root.join("profiles")))
}

/// The layer files of `dir` as (path, text); a missing folder has none.
pub fn files(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(failed(dir, e)),
    };
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| failed(dir, e))?.path();
        if path.extension().is_some_and(|x| x == "toml") && path.is_file() {
            paths.push(path);
        }
    }
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).map_err(|e| failed(&path, e))?;
            Ok((path.display().to_string(), text))
        })
        .collect()
}

/// The layer of `project`, when a file declares it.
pub fn layer_of(dir: &Path, project: &str) -> Result<Option<(String, LayerFile)>, String> {
    pick_layer(&files(dir)?, project).map_err(|e| e.to_string())
}

fn new_path(dir: &Path, project: &str) -> PathBuf {
    let stem: String = project
        .chars()
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() || "._-".contains(c) => c,
            _ => '-',
        })
        .collect();
    let mut path = dir.join(format!("{stem}.toml"));
    let mut n = 1;
    while path.exists() {
        n += 1;
        path = dir.join(format!("{stem}-{n}.toml"));
    }
    path
}

fn conflicted(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
}

/// Locks the folder for a change until the returned file is dropped.
fn lock(dir: &Path) -> Result<File, String> {
    let path = dir.join(".lock");
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(failed)?;
    lock.lock().map_err(failed)?;
    Ok(lock)
}

/// What the hub sets for one project.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectValues {
    /// The files that name the project.
    pub files: Vec<String>,
    /// The values, one entry per profile: `build (mem_mb 4096, cpu 2)`.
    pub values: Vec<String>,
}

/// The files and the values of `project`, of every file that names it; a file that cannot be
/// read is an error, because it may be one of them.
pub fn project_values(dir: &Path, project: &str) -> Result<ProjectValues, String> {
    let mut out = ProjectValues::default();
    for (file, text) in files(dir)? {
        let layer = parse_layer_file(&file, &text).map_err(|e| e.to_string())?;
        if !same_project(&layer.project, project) {
            continue;
        }
        out.files.push(file);
        for (name, values) in &layer.profiles {
            let set: Vec<String> = pairs(values)
                .into_iter()
                .filter_map(|(key, value)| Some(format!("{key} {}", value?)))
                .collect();
            if !set.is_empty() {
                out.values.push(format!("{name} ({})", set.join(", ")));
            }
        }
    }
    Ok(out)
}

/// The files of a project renamed so that nothing reads them, under the lock of the folder. They
/// return to their names when it is dropped before [`SetAside::delete`].
pub struct SetAside {
    held: ProjectValues,
    moved: Vec<(PathBuf, PathBuf)>,
    _lock: Option<File>,
}

impl SetAside {
    /// Deletes the files and returns what they held. A file that cannot be deleted is an error
    /// and gets its name back, so its values stay in force and can be deleted again.
    pub fn delete(mut self) -> Result<ProjectValues, String> {
        let mut failed = Vec::new();
        self.moved
            .retain(|(file, aside)| match std::fs::remove_file(aside) {
                Ok(()) => false,
                Err(e) => {
                    failed.push(format!("{}: {e}", file.display()));
                    true
                }
            });
        match failed.is_empty() {
            true => Ok(std::mem::take(&mut self.held)),
            false => Err(failed.join("; ")),
        }
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        for (file, aside) in &self.moved {
            let _ = std::fs::rename(aside, file);
        }
    }
}

/// Sets every file of `project` aside; when one cannot be, all of them stay.
pub fn set_aside(dir: &Path, project: &str) -> Result<SetAside, String> {
    let mut out = SetAside {
        held: ProjectValues::default(),
        moved: Vec::new(),
        _lock: None,
    };
    if !dir.is_dir() {
        return Ok(out);
    }
    out._lock = Some(lock(dir)?);
    out.held = project_values(dir, project)?;
    for name in &out.held.files {
        let aside = PathBuf::from(format!("{name}.forgotten"));
        std::fs::rename(name, &aside).map_err(|e| format!("{name}: {e}"))?;
        out.moved.push((PathBuf::from(name), aside));
    }
    Ok(out)
}

fn pairs(values: &ResourceLayer) -> [(&'static str, Option<u64>); 4] {
    [
        ("timeout_s", values.timeout_s),
        ("mem_mb", values.mem_mb),
        ("cpu", values.cpu.map(u64::from)),
        ("disk_mb", values.disk_mb),
    ]
}

/// Rewrites the file of `project` with `edit` applied to its `[profile]` table, under a lock of
/// the folder; a new file is made only when `create` is set.
fn change(
    dir: &Path,
    project: &str,
    create: bool,
    edit: impl FnOnce(&mut dyn TableLike),
) -> Result<PathBuf, String> {
    let failed = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    std::fs::create_dir_all(dir).map_err(|e| failed(dir, e))?;
    let _lock = lock(dir)?;
    let found = files(dir)?;
    if let Some((path, _)) = found.iter().find(|(_, text)| conflicted(text)) {
        return Err(format!("{path}: has a merge conflict; resolve it first"));
    }
    let picked = pick_layer(&found, project).map_err(|e| e.to_string())?;
    let (path, text) = match picked {
        Some((path, _)) => {
            let text = found.into_iter().find(|(p, _)| *p == path);
            (
                PathBuf::from(path),
                text.map(|(_, t)| t).unwrap_or_default(),
            )
        }
        None if create => (new_path(dir, project), String::new()),
        None => return Err(format!("the hub sets no values for project {project}")),
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !doc.contains_key("project") {
        doc.insert("project", toml_edit::value(project));
    }
    let profiles = doc.entry("profile").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    let profiles = profiles
        .as_table_like_mut()
        .ok_or_else(|| format!("{}: `profile` is not a table", path.display()))?;
    edit(profiles);
    let next = path.with_extension("toml.tmp");
    std::fs::write(&next, doc.to_string()).map_err(|e| failed(&next, e))?;
    std::fs::rename(&next, &path).map_err(|e| failed(&path, e))?;
    Ok(path)
}

fn put(table: &mut dyn TableLike, key: &str, value: u64) {
    let mut new = Value::from(i64::try_from(value).unwrap_or(i64::MAX));
    match table.get_mut(key).and_then(Item::as_value_mut) {
        Some(old) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        None => {
            table.insert(key, Item::Value(new));
        }
    }
}

/// Sets the given values of `profile` in the file of `project`, creating it when there is none;
/// returns the file.
pub fn set_values(
    dir: &Path,
    project: &str,
    profile: &str,
    values: &ResourceLayer,
) -> Result<PathBuf, String> {
    change(dir, project, true, |profiles| {
        if !profiles.contains_key(profile) {
            profiles.insert(profile, Item::Table(Table::new()));
        }
        let Some(table) = profiles.get_mut(profile).and_then(Item::as_table_like_mut) else {
            return;
        };
        for (key, value) in pairs(values) {
            if let Some(value) = value {
                put(table, key, value);
            }
        }
    })
}

/// Removes `keys` of `profile`, all of them when `keys` is empty; returns the file.
pub fn unset_values(
    dir: &Path,
    project: &str,
    profile: &str,
    keys: &[String],
) -> Result<PathBuf, String> {
    change(dir, project, false, |profiles| {
        let mut empty = keys.is_empty();
        if let Some(table) = profiles.get_mut(profile).and_then(Item::as_table_like_mut) {
            for key in keys {
                table.remove(key);
            }
            empty = empty || table.is_empty();
        }
        if empty {
            profiles.remove(profile);
        }
    })
}

/// What `doctor` reports about the folder: files that cannot be read, projects declared twice,
/// folders that are gone and, for `current` (project, profile names), entries without a profile.
pub fn findings(dir: &Path, current: Option<(&str, &[String])>) -> Vec<String> {
    let all = match files(dir) {
        Ok(all) => all,
        Err(e) => return vec![e],
    };
    let mut out = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for (file, text) in all {
        let layer = match parse_layer_file(&file, &text) {
            Ok(layer) => layer,
            Err(e) => {
                out.push(e.to_string());
                continue;
            }
        };
        if let Some((_, first)) = seen.iter().find(|(p, _)| same_project(p, &layer.project)) {
            out.push(format!(
                "project {} is declared in more than one file: {first}, {file}",
                layer.project
            ));
        }
        let folder = Path::new(&layer.project);
        if folder.is_absolute() && !folder.is_dir() {
            out.push(format!(
                "{file}: the project folder {} does not exist",
                layer.project
            ));
        }
        if let Some((project, known)) = current {
            if same_project(project, &layer.project) {
                out.extend(orphans(&layer, known).into_iter().map(|name| {
                    format!("{file}: values for profile {name}, which the repository does not have")
                }));
            }
        }
        seen.push((layer.project, file));
    }
    out
}

/// The entries of `layer` that name no profile of `known`.
pub fn orphans(layer: &LayerFile, known: &[String]) -> Vec<String> {
    layer
        .profiles
        .keys()
        .filter(|name| !known.contains(name))
        .cloned()
        .collect()
}
