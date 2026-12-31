use crate::common::TempDir;
use std::process::{Command, Output, Stdio};

fn run_unread(dir: &TempDir, args: &[&str]) -> Output {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    drop(reader);
    Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("--state-dir")
        .arg(dir.path().join("state"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .args(args)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .expect("the binary runs")
}

#[test]
fn a_command_whose_stdout_is_closed_does_not_panic() {
    let dir = TempDir::new("closed-stdout");
    for args in [&["doctor"][..], &["secret", "list"], &["--help"]] {
        let out = run_unread(&dir, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert_ne!(out.status.code(), Some(101), "{args:?}: {err}");
    }
}

#[test]
fn a_change_is_finished_when_stdout_is_closed() {
    let dir = TempDir::new("closed-stdout-change");
    let runner = dir.path().join("state").join("runner").join("r1");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        runner.join("runner.toml"),
        format!("mem_mb = 1024\ncpu = 1\n{}", crate::common::env_path_toml()),
    )
    .unwrap();
    let out = run_unread(&dir, &["config", "set", "runner:r1", "cpu", "2"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
    let text = std::fs::read_to_string(runner.join("runner.toml")).unwrap();
    assert!(text.contains("cpu = 2"), "{text}");
}
