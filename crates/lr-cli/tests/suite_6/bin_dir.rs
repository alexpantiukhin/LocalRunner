use lr_cli::commands::setup::bin_dir;
use lr_cli::os_service::runner_service::{self, service_program, RunnerServiceInputs};
use lr_cli::os_service::{Action, Os};
use std::path::{Path, PathBuf};

fn paths(dirs: &[&str]) -> Vec<PathBuf> {
    dirs.iter()
        .map(|d| Path::new(d).join("localrunner"))
        .collect()
}

#[test]
fn the_directory_of_the_services_is_taken_without_the_flag() {
    let found = bin_dir(None, &paths(&["/a", "/a"]), None, || Ok("/d".into()));
    assert_eq!(found, Ok(PathBuf::from("/a")));
    let own = bin_dir(None, &paths(&["/a"]), Some(Path::new("/a")), || {
        Ok("/d".into())
    });
    assert_eq!(own, Ok(PathBuf::from("/a")));
}

#[test]
fn the_flag_wins_and_without_services_the_default_directory_stays() {
    let flagged = bin_dir(
        Some("/f".into()),
        &paths(&["/a"]),
        Some(Path::new("/b")),
        || Ok("/d".into()),
    );
    assert_eq!(flagged, Ok(PathBuf::from("/f")));
    let none = bin_dir(None, &[], Some(Path::new("/b")), || Ok("/d".into()));
    assert_eq!(none, Ok(PathBuf::from("/d")));
}

#[test]
fn a_disagreement_is_refused_and_names_the_flag() {
    let several = bin_dir(None, &paths(&["/a", "/b"]), None, || Ok("/d".into()))
        .expect_err("two directories");
    let running = bin_dir(None, &paths(&["/a"]), Some(Path::new("/b")), || {
        Ok("/d".into())
    })
    .expect_err("this binary is installed elsewhere");
    for why in [&several, &running] {
        assert!(why.contains("--dir"), "{why}");
    }
    assert!(
        several.contains("/a") && several.contains("/b"),
        "{several}"
    );
    assert!(
        running.contains("/a") && running.contains("/b"),
        "{running}"
    );
}

#[test]
fn the_program_of_a_runner_service_of_this_state_directory_is_read_from_its_definition() {
    let os = Os::current();
    let exe = PathBuf::from(if cfg!(windows) {
        r"D:\tools\localrunner.exe"
    } else {
        "/opt/tools/localrunner"
    });
    let state = PathBuf::from(if cfg!(windows) {
        r"D:\state"
    } else {
        "/opt/state"
    });
    let inputs = RunnerServiceInputs {
        os,
        name: "r1".into(),
        exe: exe.clone(),
        state_dir: state.clone(),
        config_dir: None,
        user: "alex".into(),
        secret_files: Vec::new(),
        granted_files: Vec::new(),
    };
    let definition = runner_service::install(&inputs)
        .into_iter()
        .find_map(|a| match a {
            Action::WriteFile { contents, .. } => Some(contents),
            Action::Run { args, .. } if args.first().is_some_and(|w| w == "create") => {
                let at = args.iter().position(|w| w == "binPath=")?;
                args.get(at + 1).cloned()
            }
            _ => None,
        })
        .expect("a definition or a command line");
    assert_eq!(service_program(os, &definition, &state), Some(exe));
    assert_eq!(service_program(os, &definition, &state.join("other")), None);
}
