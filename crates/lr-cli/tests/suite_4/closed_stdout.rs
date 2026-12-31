use crate::common::TempDir;
use std::process::{Command, Output, Stdio};

fn run_unread(dir: &TempDir, args: &[&str]) -> Output {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    drop(reader);
    run_into(dir, args, writer.into())
}

#[cfg(unix)]
fn run_unwritable(dir: &TempDir, args: &[&str]) -> Output {
    use std::io::Write;
    use std::os::fd::OwnedFd;
    let (_reader, mut writer) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
    writer.set_nonblocking(true).unwrap();
    for chunk in [&[0u8; 4096][..], &[0u8; 1]] {
        while writer.write(chunk).is_ok() {}
    }
    run_into(dir, args, OwnedFd::from(writer).into())
}

#[cfg(windows)]
fn run_unwritable(dir: &TempDir, args: &[&str]) -> Output {
    let path = dir.path().join("read-only-handle");
    std::fs::write(&path, "").unwrap();
    let file = std::fs::File::open(&path).unwrap();
    run_into(dir, args, file.into())
}

fn run_into(dir: &TempDir, args: &[&str], stdout: Stdio) -> Output {
    Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("--state-dir")
        .arg(dir.path().join("state"))
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .args(args)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .output()
        .expect("the binary runs")
}

fn runner_config(dir: &TempDir) -> std::path::PathBuf {
    let runner = dir.path().join("state").join("runner").join("r1");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    let path = runner.join("runner.toml");
    std::fs::write(
        &path,
        format!("mem_mb = 1024\ncpu = 1\n{}", crate::common::env_path_toml()),
    )
    .unwrap();
    path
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
    let runner = runner_config(&dir);
    let out = run_unread(&dir, &["config", "set", "runner:r1", "cpu", "2"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("panicked"), "{err}");
    assert_eq!(out.status.code(), Some(0), "{err}");
    let text = std::fs::read_to_string(runner).unwrap();
    assert!(text.contains("cpu = 2"), "{text}");
}

#[test]
fn a_command_whose_stdout_cannot_be_written_fails_and_says_so() {
    let dir = TempDir::new("unwritable-stdout");
    for args in [&["doctor"][..], &["--help"], &["--version"]] {
        let out = run_unwritable(&dir, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{args:?}: {err}");
        assert!(err.contains("cannot write the output"), "{args:?}: {err}");
        assert_ne!(out.status.code(), Some(0), "{args:?}: {err}");
    }
}

#[test]
fn a_change_is_finished_and_fails_when_stdout_cannot_be_written() {
    let dir = TempDir::new("unwritable-stdout-change");
    let runner = runner_config(&dir);
    let out = run_unwritable(&dir, &["config", "set", "runner:r1", "cpu", "2"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(err.contains("cannot write the output"), "{err}");
    let text = std::fs::read_to_string(runner).unwrap();
    assert!(text.contains("cpu = 2"), "{text}");
}
