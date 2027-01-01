//! The hub layer files as the CLI and the dashboard read and change them.

use crate::paths::Layout;
use lr_core::{
    parse_layer_file, pick_layer, same_project, Amount, Formula, LayerFile, ResourceLayer,
};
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

/// The value of `--timeout` or `--cpu` (`key`) as a person types it: a whole number of at
/// least 1, or a formula of `speed`.
pub fn parse_amount(key: &str, text: &str) -> Result<Amount, String> {
    let refused = |why: &str| {
        format!(
            "--{key}: \"{text}\" is not a number or a formula ({why}); a formula has numbers, + - * /, parentheses and speed"
        )
    };
    let trimmed = text.trim();
    let amount = match trimmed.parse::<u64>() {
        Ok(0) => return Err(refused("it must be at least 1")),
        Ok(n) => Amount::Number(n),
        Err(_) => {
            Formula::parse(trimmed).map_err(|e| refused(&e.to_string()))?;
            Amount::Formula(trimmed.to_string())
        }
    };
    match amount {
        Amount::Number(n) if key == "cpu" && n > u64::from(u32::MAX) => {
            Err(refused("cpu is too large"))
        }
        amount => Ok(amount),
    }
}

const ASIDE: &str = ".forgotten";

fn is_free(path: &Path) -> bool {
    matches!(std::fs::symlink_metadata(path), Err(e) if e.kind() == ErrorKind::NotFound)
}

/// A name to set `file` aside under that no other file has.
fn aside_name(file: &str) -> PathBuf {
    let mut path = PathBuf::from(format!("{file}{ASIDE}"));
    let mut n = 1;
    while std::fs::symlink_metadata(&path).is_ok() {
        n += 1;
        path = PathBuf::from(format!("{file}{ASIDE}-{n}"));
    }
    path
}

/// The name `aside` had before it was set aside, when it is such a name.
fn name_before(aside: &str) -> Option<&str> {
    let (file, rest) = aside.rsplit_once(ASIDE)?;
    let numbered = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    let ours = rest.is_empty() || rest.strip_prefix('-').is_some_and(numbered);
    (ours && file.ends_with(".toml")).then_some(file)
}

fn give_back(file: &Path, aside: &Path) -> bool {
    is_free(file) && std::fs::rename(aside, file).is_ok()
}

/// The files of a project renamed so that nothing reads them, under the lock of the folder. They
/// return to their names when it is dropped before [`SetAside::delete`]; those of a process that
/// was killed in between stay aside, and [`findings`] names them.
pub struct SetAside {
    held: ProjectValues,
    moved: Vec<(PathBuf, PathBuf)>,
    _lock: Option<File>,
}

impl SetAside {
    /// Deletes the files and returns what they held. A file that cannot be deleted gets its name
    /// back, so its values stay in force and can be deleted again, unless another file has the
    /// name by now. The error says which files are deleted and what became of each other one.
    pub fn delete(mut self) -> Result<ProjectValues, String> {
        let (mut deleted, mut stuck, mut in_force) = (Vec::new(), Vec::new(), Vec::new());
        for (file, aside) in std::mem::take(&mut self.moved) {
            match std::fs::remove_file(&aside) {
                Ok(()) => deleted.push(file.display().to_string()),
                Err(e) if give_back(&file, &aside) => {
                    in_force.push(format!("{} ({e})", file.display()));
                }
                Err(e) => stuck.push(format!("{} ({e})", aside.display())),
            }
        }
        if stuck.is_empty() && in_force.is_empty() {
            return Ok(std::mem::take(&mut self.held));
        }
        let said: Vec<String> = [
            ("deleted", deleted),
            ("not deleted but read by nothing, delete by hand", stuck),
            ("repeat the removal for the files still in force", in_force),
        ]
        .into_iter()
        .filter(|(_, files)| !files.is_empty())
        .map(|(what, files)| format!("{what}: {}", files.join(", ")))
        .collect();
        Err(said.join("; "))
    }
}

impl Drop for SetAside {
    fn drop(&mut self) {
        for (file, aside) in &self.moved {
            give_back(file, aside);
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
        let aside = aside_name(name);
        std::fs::rename(name, &aside).map_err(|e| format!("{name}: {e}"))?;
        out.moved.push((PathBuf::from(name), aside));
    }
    Ok(out)
}

fn pairs(values: &ResourceLayer) -> [(&'static str, Option<Amount>); 4] {
    [
        ("timeout_s", values.timeout_s.clone()),
        ("mem_mb", values.mem_mb.map(Amount::Number)),
        ("cpu", values.cpu.clone()),
        ("disk_mb", values.disk_mb.map(Amount::Number)),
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

fn put(table: &mut dyn TableLike, key: &str, value: Amount) {
    let mut new = match value {
        Amount::Number(n) => Value::from(i64::try_from(n).unwrap_or(i64::MAX)),
        Amount::Formula(text) => Value::from(text),
    };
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

/// The files of `dir` that a removal set aside and did not finish.
fn leftovers(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path().display().to_string())
        .filter(|path| name_before(path).is_some())
        .collect();
    out.sort();
    out
}

/// What `doctor` reports about the folder: files that cannot be read, projects declared twice,
/// folders that are gone, files left by an unfinished removal and, for `current` (project,
/// profile names), entries without a profile.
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
    for aside in leftovers(dir) {
        let back = name_before(&aside).unwrap_or_default();
        out.push(format!(
            "{aside}: hub values set aside by a removal that did not finish, nothing reads them; to restore them, rename it to {back} (if that file exists, copy the values into it), else delete it"
        ));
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
