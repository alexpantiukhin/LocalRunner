//! What `upgrade` does after the binary: the plugins of the coding agents and the compose files,
//! and the one summary printed at the very end with their results.

use super::confirm::Console;
use super::plugin_update::{offer_updates_for, Agents, Selection};
use super::upgrade_cmd::{exit_with_service, Ended};
use super::upgrade_compose::{hint_lines, offer, Containers, Docker, Inputs};
use crate::render::Out;
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};

/// What the steps after the replacement need.
pub struct Tail<'a> {
    /// The version of the new binary.
    pub new: &'a str,
    /// Agree without asking.
    pub yes: bool,
    /// Only list what would be done.
    pub dry_run: bool,
    /// `--plugins`.
    pub plugins: Option<&'a Selection>,
    /// The current directory.
    pub here: Option<&'a Path>,
    /// `--compose`.
    pub compose: &'a [PathBuf],
    /// The warning about a broker service that is still on another version.
    pub service: Option<&'a str>,
}

/// Runs the plugin and compose steps when the binary of `ended` is current, and gives the exit
/// code with the lines that end the output: what a dry run would do, then the summary with the
/// results of those steps and of the broker service. `busy` gives the names of the runners that
/// have a running job; it is asked right before the compose offer, after the plugin step.
pub async fn finish<D: Docker + Containers, B: Future<Output = BTreeSet<String>>>(
    ended: Ended,
    tail: &Tail<'_>,
    agents: &dyn Agents,
    docker: &D,
    busy: impl FnOnce() -> B,
    console: &mut Console<'_>,
    out: &Out,
) -> (i32, Vec<String>) {
    let mut results = Vec::new();
    if ended.current {
        offer_updates_for(
            agents,
            tail.new,
            tail.yes,
            tail.dry_run,
            tail.plugins,
            tail.here,
            console,
            &mut |line| results.push(line.to_string()),
        );
        if tail.compose.is_empty() && !tail.dry_run {
            results.extend(hint_lines(docker, tail.new, |p| {
                std::fs::read_to_string(p).ok()
            }));
        }
        if !tail.compose.is_empty() {
            let busy = busy().await;
            let inputs = Inputs {
                new: tail.new,
                yes: tail.yes,
                dry_run: tail.dry_run,
                busy: &busy,
            };
            results.extend(offer(tail.compose, &inputs, docker, console));
        }
    }
    results.extend(tail.service.map(str::to_string));
    let code = exit_with_service(ended.code, 0, tail.service.is_some());
    let mut report = ended.report;
    let mut lines = Vec::new();
    if tail.dry_run {
        lines = results;
    } else {
        for line in &results {
            report.marked(line);
        }
    }
    lines.extend(report.lines(out));
    (code, lines)
}
