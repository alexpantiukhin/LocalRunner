//! The resource values a hub sets over the profiles of a repository.

use crate::{Formula, Identity, Profile, StepSpec, SPEED_ONE};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The values a hub sets for one profile.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceLayer {
    /// Job timeout in seconds, or a formula of `speed`.
    pub timeout_s: Option<Amount>,
    /// Memory in MB.
    pub mem_mb: Option<u64>,
    /// CPU count, or a formula of `speed`.
    pub cpu: Option<Amount>,
    /// Disk in MB.
    pub disk_mb: Option<u64>,
}

/// A value of the hub layer that may depend on the speed of the runner.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Amount {
    /// The same value on every runner.
    Number(u64),
    /// A formula, see [`Formula`].
    Formula(String),
}

impl Amount {
    /// The value at speed 1; `None` for a text that is not a formula.
    pub fn base(&self) -> Option<u64> {
        match self {
            Amount::Number(n) => Some(*n),
            Amount::Formula(text) => Formula::parse(text).ok()?.eval(SPEED_ONE),
        }
    }

    /// The formula, when the value is one.
    pub fn formula(&self) -> Option<&str> {
        match self {
            Amount::Number(_) => None,
            Amount::Formula(text) => Some(text),
        }
    }
}

impl std::fmt::Display for Amount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Amount::Number(n) => write!(f, "{n}"),
            Amount::Formula(text) => f.write_str(text),
        }
    }
}

impl From<u64> for Amount {
    fn from(value: u64) -> Amount {
        Amount::Number(value)
    }
}

/// One file of the hub layer: the values of the profiles of one project.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayerFile {
    /// Project name, or the folder of a project without an origin.
    pub project: String,
    /// Values by profile name.
    #[serde(default, rename = "profile")]
    pub profiles: BTreeMap<String, ResourceLayer>,
}

/// Why the hub layer cannot be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LayerError {
    /// A file that cannot be read as a layer file.
    #[error("{file}: {reason}")]
    Invalid {
        /// The file.
        file: String,
        /// What is wrong.
        reason: String,
    },
    /// Two or more files declare one project.
    #[error("project {project} is declared in more than one file: {}", files.join(", "))]
    Duplicate {
        /// The project.
        project: String,
        /// The files.
        files: Vec<String>,
    },
}

/// Parses one layer file; `file` names it in errors.
pub fn parse_layer_file(file: &str, text: &str) -> Result<LayerFile, LayerError> {
    let invalid = |reason: String| LayerError::Invalid {
        file: file.to_string(),
        reason,
    };
    let parsed: LayerFile = toml::from_str(text).map_err(|e| invalid(e.to_string()))?;
    if parsed.project.trim().is_empty() {
        return Err(invalid("project is empty".into()));
    }
    for (name, values) in &parsed.profiles {
        for (key, amount) in [("timeout_s", &values.timeout_s), ("cpu", &values.cpu)] {
            if let Some(Amount::Formula(text)) = amount {
                if let Err(e) = Formula::parse(text) {
                    return Err(invalid(format!("profile {name}: {key}: {e}")));
                }
            }
        }
        if matches!(values.cpu, Some(Amount::Number(n)) if n > u64::from(u32::MAX)) {
            return Err(invalid(format!("profile {name}: cpu is too large")));
        }
        let zero = [
            ("timeout_s", values.timeout_s == Some(Amount::Number(0))),
            ("mem_mb", values.mem_mb == Some(0)),
            ("cpu", values.cpu == Some(Amount::Number(0))),
            ("disk_mb", values.disk_mb == Some(0)),
        ]
        .into_iter()
        .find(|(_, zero)| *zero);
        if let Some((key, _)) = zero {
            return Err(invalid(format!("profile {name}: {key} must be at least 1")));
        }
    }
    Ok(parsed)
}

/// The file of `project` among `files` (name, text); any file that cannot be read is an error.
pub fn pick_layer(
    files: &[(String, String)],
    project: &str,
) -> Result<Option<(String, LayerFile)>, LayerError> {
    let mut found: Vec<(String, LayerFile)> = Vec::new();
    for (name, text) in files {
        let parsed = parse_layer_file(name, text)?;
        if same_project(&parsed.project, project) {
            found.push((name.clone(), parsed));
        }
    }
    if found.len() > 1 {
        return Err(LayerError::Duplicate {
            project: project.to_string(),
            files: found.into_iter().map(|(name, _)| name).collect(),
        });
    }
    Ok(found.pop())
}

/// The project an order belongs to: the origin name, else the folder of the repository, else
/// the folder of the profiles file.
pub fn project_key(identity: &Identity, profiles_root: &Path) -> String {
    if identity.project.contains('/') {
        return identity.project.clone();
    }
    let root = identity.repo_root.as_deref().unwrap_or(profiles_root);
    root.display().to_string()
}

/// The name the runs of the project `key` (see [`project_key`]) carry at a broker: the origin name,
/// else the name of the folder, which other projects may share.
pub fn recorded_project(key: &str) -> String {
    let folder = Path::new(key);
    match folder.file_name().filter(|_| folder.has_root()) {
        Some(name) => name.to_string_lossy().into_owned(),
        None => key.to_string(),
    }
}

/// A project a hub has had an order or a profile command for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SeenProject {
    /// The key hub values are stored under: see [`project_key`].
    pub project: String,
    /// The folder its profiles were read from.
    pub root: String,
    /// When it was last seen.
    pub seen_at: crate::Timestamp,
}

/// Whether two project keys name one project.
pub fn same_project(a: &str, b: &str) -> bool {
    let (x, y) = (Path::new(a), Path::new(b));
    if !x.is_absolute() || !y.is_absolute() {
        return a == b;
    }
    let normal = |p: &Path| {
        let text = p.components().collect::<PathBuf>().display().to_string();
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    };
    normal(x) == normal(y)
}

/// Puts the values of `layer` into `profile` and names the keys set.
pub fn apply_layer(profile: &mut Profile, layer: &ResourceLayer) -> Vec<&'static str> {
    let mut applied = Vec::new();
    let overrides = &mut profile.platform_overrides;
    if let Some(timeout) = layer.timeout_s.as_ref().and_then(Amount::base) {
        applied.push("timeout_s");
        profile.timeout_s = Some(timeout);
        overrides.values_mut().for_each(|o| o.timeout_s = None);
        let commands = std::iter::once((profile.from_command, &mut profile.steps))
            .chain(
                profile
                    .zone_steps
                    .values_mut()
                    .map(|z| (z.from_command, &mut z.steps)),
            )
            .chain(
                profile
                    .variants
                    .iter_mut()
                    .map(|v| (v.from_command, &mut v.steps)),
            );
        for (from_command, steps) in commands {
            if from_command {
                steps.iter_mut().for_each(|s| s.timeout_s = timeout);
            }
        }
    }
    if let Some(mem) = layer.mem_mb {
        applied.push("mem_mb");
        profile.mem_mb = Some(mem);
        overrides.values_mut().for_each(|o| o.mem_mb = None);
        each_step(profile, |s| s.mem_mb = None);
    }
    if let Some(cpu) = layer
        .cpu
        .as_ref()
        .and_then(Amount::base)
        .map(|c| u32::try_from(c).unwrap_or(u32::MAX))
    {
        applied.push("cpu");
        profile.cpu = Some(cpu);
        profile
            .platform_overrides
            .values_mut()
            .for_each(|o| o.cpu = None);
        each_step(profile, |s| s.cpu = None);
    }
    if let Some(disk) = layer.disk_mb {
        applied.push("disk_mb");
        profile.disk_mb = Some(disk);
        profile
            .platform_overrides
            .values_mut()
            .for_each(|o| o.disk_mb = None);
    }
    applied
}

fn each_step(profile: &mut Profile, change: impl Fn(&mut StepSpec)) {
    profile
        .steps
        .iter_mut()
        .chain(profile.zone_steps.values_mut().flat_map(|z| &mut z.steps))
        .chain(profile.variants.iter_mut().flat_map(|v| &mut v.steps))
        .chain(
            profile
                .platform_overrides
                .values_mut()
                .flat_map(|o| o.steps.iter_mut().flatten()),
        )
        .for_each(change);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_profiles, Requirements};

    const PROFILE: &str = r#"
[profile.x]
zones = ["local"]
timeout_s = 3600
cpu = 2
platforms = ["linux", "windows"]
steps = [
  { name = "a", command = "a", timeout_s = 120, mem_mb = 8000 },
  { name = "b", command = "b", timeout_s = 1200 },
]

[profile.x.platform.windows]
mem_mb = 9000

[profile.one]
zones = ["local"]
command = "c"
timeout_s = 1800
"#;

    fn profile(name: &str) -> Profile {
        parse_profiles(PROFILE)
            .unwrap()
            .into_iter()
            .find(|p| p.name == name)
            .unwrap()
    }

    fn file(name: &str, text: &str) -> (String, String) {
        (name.to_string(), text.to_string())
    }

    fn identity(project: &str, repo_root: Option<&str>) -> Identity {
        let facts = crate::SenderFacts {
            os_user: "u".into(),
            host: "h".into(),
            sender_pid: 1,
            sender_start: None,
            cwd: PathBuf::from("/w/cwd"),
            worktree_root: None,
            repo_root: repo_root.map(PathBuf::from),
            origin: None,
        };
        let mut id = crate::identity_from_session("l", None, facts).unwrap();
        id.project = project.into();
        id
    }

    #[test]
    fn parses_the_four_keys() {
        let parsed = parse_layer_file(
            "f.toml",
            "project = \"a/b\"\n[profile.x]\ntimeout_s = 5\nmem_mb = 4096\ncpu = 3\ndisk_mb = 7\n",
        )
        .unwrap();
        assert_eq!(parsed.project, "a/b");
        assert_eq!(
            parsed.profiles["x"],
            ResourceLayer {
                timeout_s: Some(5.into()),
                mem_mb: Some(4096),
                cpu: Some(3.into()),
                disk_mb: Some(7),
            }
        );
    }

    #[test]
    fn refuses_an_unknown_key_a_zero_and_a_missing_project() {
        for (text, part) in [
            ("project = \"a/b\"\n[profile.x]\ntags = [\"t\"]\n", "tags"),
            ("[profile.x]\nmem_mb = 1\n", "project"),
            ("project = \"a/b\"\n[profile.x]\nmem_mb = 0\n", "mem_mb"),
            ("project = \"\"\n", "project"),
        ] {
            match parse_layer_file("f.toml", text) {
                Err(LayerError::Invalid { file, reason }) => {
                    assert_eq!(file, "f.toml");
                    assert!(reason.contains(part), "{reason}");
                }
                other => panic!("{text}: {other:?}"),
            }
        }
    }

    #[test]
    fn picks_the_file_of_the_project() {
        let files = [
            file("a.toml", "project = \"a/a\"\n"),
            file("b.toml", "project = \"a/b\"\n[profile.x]\nmem_mb = 1\n"),
        ];
        assert_eq!(pick_layer(&files, "a/b").unwrap().unwrap().0, "b.toml");
        assert_eq!(pick_layer(&files, "a/c").unwrap(), None);
    }

    #[test]
    fn two_files_of_one_project_are_an_error() {
        let files = [
            file("a.toml", "project = \"a/b\"\n"),
            file("b.toml", "project = \"a/b\"\n"),
        ];
        assert_eq!(
            pick_layer(&files, "a/b"),
            Err(LayerError::Duplicate {
                project: "a/b".into(),
                files: vec!["a.toml".into(), "b.toml".into()],
            })
        );
    }

    #[test]
    fn an_invalid_file_is_an_error_even_for_another_project() {
        let files = [file("a.toml", "nonsense")];
        assert!(matches!(
            pick_layer(&files, "a/b"),
            Err(LayerError::Invalid { .. })
        ));
    }

    #[test]
    fn hub_value_beats_step_and_platform_values() {
        let mut p = profile("x");
        let applied = apply_layer(
            &mut p,
            &ResourceLayer {
                mem_mb: Some(4096),
                ..ResourceLayer::default()
            },
        );
        assert_eq!(applied, ["mem_mb"]);
        for platform in ["linux", "windows"] {
            let needs = Requirements::from_profile(&p, Some(platform)).unwrap();
            assert_eq!(needs.mem_mb, 4096, "{platform}");
        }
    }

    #[test]
    fn a_raised_timeout_keeps_the_step_timeouts_of_steps() {
        let layer = ResourceLayer {
            timeout_s: Some(5400.into()),
            ..ResourceLayer::default()
        };
        let mut p = profile("x");
        apply_layer(&mut p, &layer);
        assert_eq!(p.job_timeout_s(), 5400);
        let steps: Vec<u64> = p.steps.iter().map(|s| s.timeout_s).collect();
        assert_eq!(steps, [120, 1200]);

        let mut one = profile("one");
        apply_layer(&mut one, &layer);
        assert_eq!(one.job_timeout_s(), 5400);
        assert_eq!(one.steps[0].timeout_s, 5400);
    }

    #[test]
    fn a_hub_value_declares_what_the_profile_left_to_the_run() {
        let mut p = profile("one");
        assert!(p.undeclared().mem);
        apply_layer(
            &mut p,
            &ResourceLayer {
                mem_mb: Some(10),
                ..ResourceLayer::default()
            },
        );
        assert!(!p.undeclared().mem);
    }

    #[test]
    fn the_key_is_the_origin_name_else_the_repository_path() {
        let root = Path::new("/w/tree");
        assert_eq!(project_key(&identity("o/r", Some("/w/main")), root), "o/r");
        assert_eq!(
            project_key(&identity("main", Some("/w/main")), root),
            "/w/main"
        );
        assert_eq!(project_key(&identity("tree", None), root), "/w/tree");
    }

    #[test]
    fn runs_carry_the_origin_name_else_the_name_of_the_folder() {
        assert_eq!(recorded_project("o/r"), "o/r");
        assert_eq!(recorded_project("group/sub/r"), "group/sub/r");
        assert_eq!(recorded_project("/w/main"), "main");
        #[cfg(windows)]
        assert_eq!(recorded_project("D:\\Work\\Tool"), "Tool");
        let root = Path::new("/w/tree");
        for id in [
            identity("o/r", Some("/w/main")),
            identity("main", Some("/w/main")),
            identity("tree", None),
        ] {
            assert_eq!(recorded_project(&project_key(&id, root)), id.project);
        }
    }

    #[test]
    fn names_match_exactly() {
        assert!(same_project("o/r", "o/r"));
        assert!(!same_project("o/r", "O/R"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_match_ignoring_case_and_separators() {
        assert!(same_project("D:\\Work\\Tool", "d:/work/tool/"));
        assert!(!same_project("D:\\Work\\Tool", "D:\\Work\\Other"));
    }
}
