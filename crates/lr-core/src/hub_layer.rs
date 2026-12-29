//! The resource values a hub sets over the profiles of a repository.

use crate::{Identity, Profile};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The values a hub sets for one profile.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceLayer {
    /// Job timeout in seconds.
    pub timeout_s: Option<u64>,
    /// Memory in MB.
    pub mem_mb: Option<u64>,
    /// CPU count.
    pub cpu: Option<u32>,
    /// Disk in MB.
    pub disk_mb: Option<u64>,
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
    todo!("{file}{text}")
}

/// The file of `project` among `files` (name, text); any file that cannot be read is an error.
pub fn pick_layer(
    files: &[(String, String)],
    project: &str,
) -> Result<Option<(String, LayerFile)>, LayerError> {
    todo!("{files:?}{project}")
}

/// The project an order belongs to: the origin name, else the folder of the repository, else
/// the folder of the profiles file.
pub fn project_key(identity: &Identity, profiles_root: &Path) -> String {
    todo!("{identity:?}{profiles_root:?}")
}

/// Whether two project keys name one project.
pub fn same_project(a: &str, b: &str) -> bool {
    todo!("{a}{b}")
}

/// Puts the values of `layer` into `profile` and names the keys set.
pub fn apply_layer(profile: &mut Profile, layer: &ResourceLayer) -> Vec<&'static str> {
    todo!("{profile:?}{layer:?}")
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
                timeout_s: Some(5),
                mem_mb: Some(4096),
                cpu: Some(3),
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
            timeout_s: Some(5400),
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
