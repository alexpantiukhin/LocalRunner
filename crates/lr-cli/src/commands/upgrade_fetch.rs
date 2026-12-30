//! `upgrade` run from the installed binary: fetch (or take from disk) a release, verify it, and
//! hand the rest to the downloaded binary, which replaces this one.

use super::args::UpgradeArgs;
use super::plugin_update::Selection;
use super::slow;
use super::upgrade_cmd::{parse_version, Version};
use crate::paths::Layout;
use crate::release::{fetch_release_with, from_offline, latest_version, Fetch};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Runs the downloaded binary with an argument list and returns its exit code.
pub type Spawn<'a> = dyn Fn(&Path, &[String]) -> Result<i32, String> + 'a;

const REPORT_EVERY: u64 = 8 * 1024 * 1024;

/// A line is also due when this long has passed since the last one, so a slow link is never
/// silent.
const REPORT_AFTER: std::time::Duration = std::time::Duration::from_secs(2);

const REWRITE_AFTER: std::time::Duration = std::time::Duration::from_millis(200);

/// Decides which progress lines of a download are printed: one for every 8 MB, one every 2 s, and
/// one when the file is complete, so a long download is never silent and a short one is not
/// noisy. A line has the percent, the rate and the time left when the total is known. A line that
/// is rewritten in place ([`Progress::in_place`]) is due every 200 ms and at completion.
#[derive(Debug, Default)]
pub struct Progress {
    name: String,
    reported: u64,
    began: std::time::Duration,
    last: std::time::Duration,
    in_place: bool,
}

impl Progress {
    /// Progress for a line rewritten in place: it starts with `downloading` instead of the
    /// file name, so it fits 80 columns.
    pub fn in_place() -> Progress {
        Progress {
            in_place: true,
            ..Progress::default()
        }
    }

    /// The line for `done` bytes of `name` (`total` when the server told it) after `elapsed`
    /// since the download began, if one is due.
    pub fn observe(
        &mut self,
        name: &str,
        done: u64,
        total: Option<u64>,
        elapsed: std::time::Duration,
    ) -> Option<String> {
        if self.name != name || done < self.reported {
            self.name = name.to_string();
            self.reported = 0;
            self.began = elapsed;
            self.last = elapsed;
        }
        let finished = total == Some(done);
        let pause = if self.in_place {
            REWRITE_AFTER
        } else {
            REPORT_AFTER
        };
        let size_due = !self.in_place && done - self.reported >= REPORT_EVERY;
        let time_due = done > self.reported && elapsed.saturating_sub(self.last) >= pause;
        if !finished && !size_due && !time_due {
            return None;
        }
        self.reported = done;
        self.last = elapsed;
        let mb = |n: u64| n.div_ceil(1024 * 1024);
        let secs = elapsed.saturating_sub(self.began).as_secs_f64();
        let rate = (secs > 0.0).then_some(done as f64 / secs);
        let name = if self.in_place { "downloading" } else { name };
        let speed = rate.map_or(String::new(), |r| format!(", {:.1} MB/s", r / 1048576.0));
        Some(match total {
            Some(total) => {
                let percent = (done.saturating_mul(100) / total.max(1)).min(100);
                let left = match (rate, finished) {
                    (Some(r), false) if r > 0.0 => {
                        format!(
                            ", about {} s left",
                            ((total - done) as f64 / r).ceil() as u64
                        )
                    }
                    _ => String::new(),
                };
                format!(
                    "  {name}: {} of {} MB ({percent}%){speed}{left}",
                    mb(done),
                    mb(total)
                )
            }
            None => format!("  {name}: {} MB{speed}", mb(done)),
        })
    }
}

/// What `--compose` does with its files and why a release is fetched for it; empty without files.
pub fn compose_note(files: &[PathBuf]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let list: String = files
        .iter()
        .map(|f| format!("\n    {}", f.display()))
        .collect();
    format!(
        "  --compose edits the image tag in place in:{list}\n  the release is downloaded and verified first: the new binary does the work"
    )
}

/// Whether `exe` is the file installed at `installed`.
pub fn is_installed(exe: &Path, installed: &Path) -> bool {
    matches!((exe.canonicalize(), installed.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// The command line the downloaded binary gets: this installation's directories, then `upgrade`
/// with the flags of this call except `--version` and `--offline`, which only this side needs.
pub fn relaunch_args(layout: &Layout, args: &UpgradeArgs) -> Vec<String> {
    let mut out = vec![
        "--state-dir".to_string(),
        layout.root.display().to_string(),
        "--config-dir".to_string(),
        layout.config.display().to_string(),
    ];
    if args.no_elevate {
        out.push("--no-elevate".to_string());
    }
    out.push("upgrade".to_string());
    if let Some(dir) = &args.dir {
        out.extend(["--dir".to_string(), dir.display().to_string()]);
    }
    for (on, flag) in [
        (args.yes, "--yes"),
        (args.cancel, "--cancel"),
        (args.allow_elevated, "--allow-elevated"),
        (args.dry_run, "--dry-run"),
    ] {
        if on {
            out.push(flag.to_string());
        }
    }
    if let Some(selection) = &args.plugins {
        out.extend(["--plugins".to_string(), selection.to_string()]);
    }
    for file in &args.compose {
        out.extend(["--compose".to_string(), file.display().to_string()]);
    }
    if let Some(limit) = args.wait_timeout {
        out.extend([
            "--wait-timeout".to_string(),
            format!("{}s", limit.as_secs()),
        ]);
    }
    out
}

fn scratch_dir() -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("lr-upgrade-{}-{nanos}-{n}", std::process::id()));
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    builder
        .create(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(dir)
}

/// Gets and verifies the release the flags ask for, runs the downloaded binary through `spawn`
/// with [`relaunch_args`] and returns its exit code. Nothing is started for a release that does
/// not verify; the downloaded files are removed afterwards.
pub fn fetch_and_relaunch(
    layout: &Layout,
    args: &UpgradeArgs,
    fetch: &dyn Fetch,
    keys: &[String],
    spawn: &Spawn,
) -> Result<i32, String> {
    fetch_and_relaunch_with(
        layout,
        args,
        fetch,
        keys,
        &super::upgrade_cmd::installed_version,
        spawn,
    )
}

const PLUGIN_STEP_SINCE: (u64, u64, u64) = (0, 13, 0);

const PLUGINS_FLAG_SINCE: (u64, u64, u64) = (0, 21, 0);

fn for_release(args: &UpgradeArgs, target: Option<&Version>) -> Result<UpgradeArgs, String> {
    let mut out = args.clone();
    let (Some(selection), Some(target)) = (&args.plugins, target) else {
        return Ok(out);
    };
    if target.number >= PLUGINS_FLAG_SINCE {
        return Ok(out);
    }
    let updates = target.number >= PLUGIN_STEP_SINCE;
    let same = match selection {
        Selection::All => updates,
        Selection::None => !updates,
        Selection::Words(words) => {
            updates
                && ["claude", "codex"]
                    .iter()
                    .all(|a| words.iter().any(|w| w == a))
        }
    };
    if !same {
        let without = if updates {
            "would offer to update every outdated plugin copy"
        } else {
            "would not update any plugin"
        };
        let (major, minor, patch) = PLUGINS_FLAG_SINCE;
        return Err(format!(
            "release {} does not know `--plugins` (it came with {major}.{minor}.{patch}) and {without}, not `--plugins {selection}`: nothing changed; run without `--plugins`, or install {major}.{minor}.{patch} or later",
            target.text
        ));
    }
    out.plugins = None;
    Ok(out)
}

/// Reads the version of a binary.
pub type Probe<'a> = dyn Fn(&Path) -> Option<Version> + 'a;

/// [`fetch_and_relaunch`] with the way the version of an `--offline` binary is read. A release
/// that cannot take `--plugins` as given is refused: before the download when the version is
/// asked for, before the binary is started when it comes from `--offline`; so is an `--offline`
/// binary whose version cannot be read.
pub fn fetch_and_relaunch_with(
    layout: &Layout,
    args: &UpgradeArgs,
    fetch: &dyn Fetch,
    keys: &[String],
    probe: &Probe,
    spawn: &Spawn,
) -> Result<i32, String> {
    let dir = scratch_dir()?;
    let run = || {
        let (binary, args) = match &args.offline {
            Some(source) => {
                println!("verifying {}", source.display());
                let checking = slow::step("verifying the release");
                let binary = from_offline(keys, source, &dir)?;
                drop(checking);
                println!("the signature and the SHA-256 match");
                let version = {
                    let _step = slow::step("reading the version of the release");
                    probe(&binary)
                };
                if version.is_none() && args.plugins.is_some() {
                    return Err(format!(
                        "the version of the binary in {} cannot be read, so it is not known whether it takes `--plugins`: nothing changed; run without `--plugins`",
                        source.display()
                    ));
                }
                let args = for_release(args, version.as_ref())?;
                (binary, args)
            }
            None => {
                let version = match &args.version {
                    Some(v) => v.trim_start_matches('v').to_string(),
                    None => {
                        let _step = slow::step("asking GitHub for the latest release");
                        latest_version(fetch)?
                    }
                };
                let args = for_release(args, parse_version(&version).as_ref())?;
                let binary = if version == env!("CARGO_PKG_VERSION") {
                    println!("{version} is installed: nothing to download");
                    this_binary_copy(&dir)?
                } else {
                    println!("downloading {version}");
                    let note = compose_note(&args.compose);
                    if !note.is_empty() {
                        println!("{note}");
                    }
                    let live = slow::is_live();
                    let mut progress = if live {
                        Progress::in_place()
                    } else {
                        Progress::default()
                    };
                    let step = slow::step(format!("downloading and verifying {version}"));
                    let began = std::time::Instant::now();
                    let fetched = fetch_release_with(
                        fetch,
                        keys,
                        &version,
                        &dir,
                        &mut |name, done, total| {
                            let Some(line) = progress.observe(name, done, total, began.elapsed())
                            else {
                                return;
                            };
                            let finished = total == Some(done);
                            if !live || finished {
                                println!("{line}");
                            }
                            if !live || !finished {
                                slow::show(&line);
                            }
                        },
                    );
                    drop(step);
                    let binary = fetched?;
                    println!("the signature and the SHA-256 match");
                    binary
                };
                (binary, args)
            }
        };
        spawn(&binary, &relaunch_args(layout, &args))
    };
    let result = run();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// A copy of this binary in `dir`, which stands for the release when the release is the version
/// installed: the copy is not the installed file, so it does the work and may replace it.
fn this_binary_copy(dir: &Path) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this binary: {e}"))?;
    let name = exe.file_name().ok_or("this binary has no file name")?;
    let copy = dir.join(name);
    std::fs::copy(&exe, &copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    Ok(copy)
}

/// Runs `binary` with `argv` on this terminal and returns its exit code. The first start of a
/// new file may take seconds (a virus scanner reads it), so it is started once for its version
/// under a step; the real run prints its own steps.
pub fn spawn_inherited(binary: &Path, argv: &[String]) -> Result<i32, String> {
    let starting = slow::step("starting the new version");
    let _ = super::upgrade_cmd::installed_version(binary);
    drop(starting);
    let _pause = slow::pause();
    #[cfg(windows)]
    super::child_handles::keep_std_handles_from_children();
    std::process::Command::new(binary)
        .args(argv)
        .status()
        .map(|s| s.code().unwrap_or(1))
        .map_err(|e| format!("{}: {e}", binary.display()))
}

#[cfg(test)]
mod tests {
    use super::scratch_dir;
    use std::collections::BTreeSet;

    #[test]
    fn scratch_directories_made_at_the_same_moment_do_not_collide() {
        let made = std::thread::scope(|s| {
            let threads: Vec<_> = (0..8)
                .map(|_| s.spawn(|| (0..50).map(|_| scratch_dir()).collect::<Vec<_>>()))
                .collect();
            threads
                .into_iter()
                .flat_map(|t| t.join().unwrap())
                .collect::<Vec<_>>()
        });
        let dirs: BTreeSet<_> = made.iter().flatten().cloned().collect();
        for dir in &dirs {
            std::fs::remove_dir(dir).unwrap();
        }
        assert_eq!(dirs.len(), 400, "{:?}", made.iter().find(|d| d.is_err()));
    }
}
