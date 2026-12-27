mod common;

use common::*;
use lr_core::{JobState, Program};
use lr_proto::{AssignSpec, JobResult};
use lr_runner::ProgramEntry;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

struct Dirs(PathBuf);

impl Dirs {
    fn new() -> Dirs {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("lr-versions-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dirs(dir)
    }

    fn program(&self, dir: &str, name: &str) -> PathBuf {
        let dir = self.0.join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        let path = dir.join(file);
        std::fs::write(&path, "").unwrap();
        executable(&path, true);
        path
    }
}

fn executable(path: &Path, yes: bool) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if yes { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = (path, yes);
}

impl Drop for Dirs {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn declare(rig: &mut Rig, name: &str, entries: &[(Option<&Path>, Option<&str>)]) {
    rig.settings.programs.insert(name.to_string());
    rig.settings.program_entries.insert(
        name.to_string(),
        entries
            .iter()
            .map(|(path, version)| ProgramEntry {
                path: path.map(Path::to_path_buf),
                version: version.map(str::to_string),
            })
            .collect(),
    );
}

fn asking(programs: &[&str]) -> AssignSpec {
    let mut spec = own_spec(vec![step("b", "make", 600)], 600);
    spec.requirements.programs = programs
        .iter()
        .map(|name| Program {
            name: name.to_string(),
            check: None,
        })
        .collect();
    spec
}

async fn run(rig: &Rig, spec: AssignSpec) -> JobResult {
    let (_c, _h) = rig.start();
    let b = Broker::accept(rig).await;
    b.assign("job-1", 1, spec).await;
    result_of(&b.until_result().await)
}

fn path_of(env: &[(String, String)]) -> Vec<PathBuf> {
    let value = &env.iter().find(|(n, _)| n == "PATH").unwrap().1;
    std::env::split_paths(value).collect()
}

fn base(rig: &Rig) -> Vec<PathBuf> {
    std::env::split_paths(rig.settings.path.as_deref().unwrap()).collect()
}

fn with_dirs(rig: &Rig, programs: &[&Path]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = programs
        .iter()
        .map(|p| p.parent().unwrap().to_path_buf())
        .collect();
    out.extend(base(rig));
    out
}

#[tokio::test]
async fn the_dirs_of_the_chosen_versions_head_the_path_in_the_order_of_the_profile() {
    let dirs = Dirs::new();
    let old = dirs.program("old", "tool");
    let new = dirs.program("new", "tool");
    let other = dirs.program("other", "helper");
    let mut rig = Rig::new();
    declare(
        &mut rig,
        "tool",
        &[(Some(&old), Some("0.5.0")), (Some(&new), Some("0.6.0"))],
    );
    declare(&mut rig, "helper", &[(Some(&other), Some("1"))]);
    let hooks = lr_runner::RunnerSettings::from_toml(
        "name = \"runner-a\"\n[[cleanup]]\nname = \"c\"\ncommand = \"x\"\n",
        rig.settings.state_dir.clone(),
    )
    .unwrap();
    rig.settings.cleanup = hooks.cleanup;
    let result = run(&rig, asking(&["helper", "tool@0.6"])).await;
    assert_eq!(result.state, JobState::Passed, "{:?}", result.detail);
    let runs = rig.process.runs();
    assert_eq!(runs.len(), 2, "the job and its cleanup hook");
    for run in runs {
        assert_eq!(path_of(&run.env), with_dirs(&rig, &[&other, &new]));
    }
}

#[tokio::test]
async fn without_a_constraint_the_first_entry_of_the_runner_is_used() {
    let dirs = Dirs::new();
    let old = dirs.program("old", "tool");
    let new = dirs.program("new", "tool");
    let mut rig = Rig::new();
    declare(
        &mut rig,
        "tool",
        &[(Some(&old), Some("0.5.0")), (Some(&new), Some("0.6.0"))],
    );
    assert_eq!(run(&rig, asking(&["tool"])).await.state, JobState::Passed);
    assert_eq!(
        path_of(&rig.process.runs()[0].env),
        with_dirs(&rig, &[&old])
    );
}

#[tokio::test]
async fn programs_without_a_version_leave_the_path_alone() {
    let dirs = Dirs::new();
    let tool = dirs.program("a", "tool");
    let mut rig = Rig::new();
    declare(&mut rig, "tool", &[(Some(&tool), None)]);
    declare(&mut rig, "named", &[(None, Some("2"))]);
    let result = run(&rig, asking(&["tool", "named@2"])).await;
    assert_eq!(result.state, JobState::Passed, "{:?}", result.detail);
    assert_eq!(path_of(&rig.process.runs()[0].env), base(&rig));
}

#[tokio::test]
async fn a_version_the_runner_no_longer_has_fails_the_job_before_its_steps() {
    let dirs = Dirs::new();
    let old = dirs.program("old", "tool");
    let mut rig = Rig::new();
    declare(&mut rig, "tool", &[(Some(&old), Some("0.5.0"))]);
    let result = run(&rig, asking(&["tool@0.6"])).await;
    assert_eq!(result.state, JobState::Failed);
    assert_eq!(
        result.detail.as_deref(),
        Some("needs tool@0.6, runner has 0.5.0")
    );
    assert!(rig.process.runs().is_empty());
}

#[tokio::test]
async fn a_versioned_requirement_of_an_absent_program_fails_the_job() {
    let rig = Rig::new();
    let result = run(&rig, asking(&["tool>=1"])).await;
    assert_eq!(result.state, JobState::Failed);
    assert_eq!(result.detail.as_deref(), Some("tool>=1 not found"));
}

#[tokio::test]
async fn a_dir_that_shadows_another_program_fails_the_job_naming_both() {
    let dirs = Dirs::new();
    let tool = dirs.program("first", "tool");
    let shadow = dirs.program("first", "helper");
    let helper = dirs.program("second", "helper");
    let mut rig = Rig::new();
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "helper", &[(Some(&helper), Some("2"))]);
    let result = run(&rig, asking(&["tool", "helper"])).await;
    assert_eq!(result.state, JobState::Failed);
    let detail = result.detail.unwrap().to_lowercase();
    for path in [shadow, helper] {
        let path = path.display().to_string().to_lowercase();
        assert!(detail.contains(&path), "{detail}");
    }
    assert!(rig.process.runs().is_empty());
}

#[tokio::test]
async fn the_runner_announces_the_versions_of_its_entries() {
    let mut rig = Rig::new();
    declare(
        &mut rig,
        "tool",
        &[(None, Some("0.5.0")), (None, Some("0.6.0"))],
    );
    declare(&mut rig, "plain", &[(None, None)]);
    let caps = rig.settings.capabilities(None);
    assert_eq!(caps.program_versions.len(), 1);
    assert_eq!(caps.program_versions["tool"], ["0.5.0", "0.6.0"]);
}

#[tokio::test]
async fn a_requirement_without_a_version_of_an_absent_program_fails_the_job() {
    let rig = Rig::new();
    let result = run(&rig, asking(&["tool"])).await;
    assert_eq!(result.state, JobState::Failed);
    assert_eq!(result.detail.as_deref(), Some("tool not found"));
    assert!(rig.process.runs().is_empty());
}

#[tokio::test]
async fn a_dir_that_shadows_a_versioned_program_without_a_path_fails_the_job() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    let shadow = dirs.program("chosen", "named");
    let named = dirs.program("system", "named");
    let mut rig = Rig::new();
    rig.settings.path = Some(named.parent().unwrap().display().to_string());
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "named", &[(None, Some("2"))]);
    let result = run(&rig, asking(&["tool", "named@2"])).await;
    assert_eq!(result.state, JobState::Failed);
    let detail = result.detail.unwrap().to_lowercase();
    for path in [shadow, named] {
        let path = path.display().to_string().to_lowercase();
        assert!(detail.contains(&path), "{detail}");
    }
    assert!(rig.process.runs().is_empty());
}

#[cfg(windows)]
#[tokio::test]
async fn names_resolve_with_the_pathext_of_the_job_environment() {
    let dirs = Dirs::new();
    let tool = dirs.program("a", "tool").with_extension("lrx");
    std::fs::write(&tool, "").unwrap();
    std::fs::remove_file(tool.with_extension("exe")).unwrap();
    let mut rig = Rig::new();
    rig.settings.job_env.insert("PATHEXT".into(), ".LRX".into());
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    let result = run(&rig, asking(&["tool"])).await;
    assert_eq!(result.state, JobState::Passed, "{:?}", result.detail);
}

async fn shadowed(rig: &Rig, programs: &[&str], paths: [PathBuf; 2]) {
    let result = run(rig, asking(programs)).await;
    assert_eq!(result.state, JobState::Failed);
    let detail = result.detail.unwrap().to_lowercase();
    for path in paths {
        let path = path.display().to_string().to_lowercase();
        assert!(detail.contains(&path), "{detail}");
    }
    assert!(rig.process.runs().is_empty());
}

#[tokio::test]
async fn a_dir_that_shadows_a_program_without_a_version_fails_the_job() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    let shadow = dirs.program("chosen", "named");
    let named = dirs.program("system", "named");
    let mut rig = Rig::new();
    rig.settings.path = Some(named.parent().unwrap().display().to_string());
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "named", &[(None, None)]);
    shadowed(&rig, &["tool", "named"], [shadow, named]).await;
}

#[tokio::test]
async fn a_dir_that_shadows_the_declared_path_of_a_program_fails_the_job() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    let shadow = dirs.program("chosen", "named");
    let named = dirs.program("elsewhere", "named");
    let mut rig = Rig::new();
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "named", &[(Some(&named), None)]);
    shadowed(&rig, &["tool", "named"], [shadow, named]).await;
}

#[tokio::test]
async fn an_added_dir_that_holds_the_declared_program_itself_is_no_shadow() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    let named = dirs.program("chosen", "named");
    let mut rig = Rig::new();
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "named", &[(Some(&named), None)]);
    let result = run(&rig, asking(&["tool", "named"])).await;
    assert_eq!(result.state, JobState::Passed, "{:?}", result.detail);
}

#[cfg(unix)]
#[tokio::test]
async fn a_chosen_file_that_cannot_be_executed_fails_the_job() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    executable(&tool, false);
    let mut rig = Rig::new();
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    let result = run(&rig, asking(&["tool"])).await;
    assert_eq!(result.state, JobState::Failed);
    let detail = result.detail.unwrap();
    assert!(detail.contains("not an executable file"), "{detail}");
    assert!(rig.process.runs().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_executed_shadows_nothing() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    executable(&dirs.program("chosen", "named"), false);
    let named = dirs.program("system", "named");
    let mut rig = Rig::new();
    rig.settings.path = Some(named.parent().unwrap().display().to_string());
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "named", &[(None, None)]);
    let result = run(&rig, asking(&["tool", "named"])).await;
    assert_eq!(result.state, JobState::Passed, "{:?}", result.detail);
}

#[tokio::test]
async fn an_added_dir_may_not_swap_what_env_path_gives_for_the_declared_path() {
    let dirs = Dirs::new();
    let tool = dirs.program("chosen", "tool");
    let declared = dirs.program("chosen", "named");
    let usual = dirs.program("system", "named");
    let mut rig = Rig::new();
    rig.settings.path = Some(usual.parent().unwrap().display().to_string());
    declare(&mut rig, "tool", &[(Some(&tool), Some("1"))]);
    declare(&mut rig, "named", &[(Some(&declared), None)]);
    shadowed(&rig, &["tool", "named"], [declared, usual]).await;
}
