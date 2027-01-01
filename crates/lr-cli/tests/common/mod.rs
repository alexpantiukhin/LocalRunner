#![allow(dead_code)]
pub mod fake_roles;
pub mod hub_events;
pub mod loopback;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

/// `[env] path` of a test `runner.toml`: jobs get the `PATH` of the test process, since
/// `[env] path` is the only source of `PATH` of a job.
pub fn env_path_toml() -> String {
    let path = std::env::var("PATH").expect("the test process has PATH");
    format!(
        "[env]\npath = {}\n\n[limits]\nmax_job_timeout_s = 3600\n",
        toml::Value::String(path)
    )
}

fn base_dir() -> PathBuf {
    let short = Path::new("/tmp");
    if cfg!(unix) && short.is_dir() {
        short.to_path_buf()
    } else {
        std::env::temp_dir()
    }
}

pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos();
        let unique = format!(
            "lr-{}-{}-{nanos:x}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let path = base_dir().join(unique).join(name);
        std::fs::create_dir_all(&path).unwrap();
        TempDir(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .env("GIT_CONFIG_GLOBAL", NULL_DEVICE)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(["-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .arg("-c")
        .arg(format!("core.hooksPath={NULL_DEVICE}"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn init_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "init"]);
}

pub fn session(
    label: &str,
    note: Option<&str>,
    cwd: &Path,
) -> Result<lr_core::Identity, lr_core::IdentityError> {
    lr_cli::facts::collect_session(label, note, cwd)
}

/// How many lines of the files of `dir/logs` hold `text`.
#[allow(dead_code)]
pub fn log_lines_with(dir: &Path, text: &str) -> usize {
    fn count(dir: &Path, text: &str) -> usize {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        entries
            .flatten()
            .map(|e| e.path())
            .map(|path| match path.is_dir() {
                true => count(&path, text),
                false => std::fs::read_to_string(path)
                    .unwrap_or_default()
                    .lines()
                    .filter(|l| l.contains(text))
                    .count(),
            })
            .sum()
    }
    count(&dir.join("logs"), text)
}
