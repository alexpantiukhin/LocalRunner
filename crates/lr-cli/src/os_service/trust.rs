//! The broker service's state directory must be controlled by the service and the
//! administrators only (spec 10.3): one that someone else created, linked elsewhere or opened
//! up is refused before anything is copied into it, then it is closed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// What decides whether a file or directory can be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// A symbolic link, junction or other reparse point.
    pub link: bool,
    /// Owner principal (SID on Windows, uid on Unix).
    pub owner: Option<String>,
    /// Who else may write: SIDs of explicit allow entries on Windows, `group` or `others` for
    /// write bits on Unix; `None` when anyone may (no DACL) or the list cannot be read.
    pub writers: Option<Vec<String>>,
    /// Hard links of a file (1 for a directory): a second name may be someone else's file.
    pub hard_links: u64,
}

/// `Ok` when `facts` show `path` is controlled by `trusted` principals only.
pub fn judge(path: &Path, facts: &Facts, trusted: &[String]) -> Result<(), String> {
    let known = |p: &str| trusted.iter().any(|t| t.eq_ignore_ascii_case(p));
    let fix = "remove it (or fix it as administrator) and install again";
    if facts.link {
        return Err(format!("{} is a link or junction; {fix}", path.display()));
    }
    if facts.hard_links > 1 {
        return Err(format!(
            "{} has {} hard links; {fix}",
            path.display(),
            facts.hard_links
        ));
    }
    match &facts.owner {
        Some(o) if known(o) => {}
        Some(o) => {
            return Err(format!(
                "{} is owned by {o}, not by an administrator or the service; {fix}",
                path.display()
            ))
        }
        None => return Err(format!("{} has no owner; {fix}", path.display())),
    }
    match &facts.writers {
        None => Err(format!(
            "{} lets anyone in or its access list cannot be read; {fix}",
            path.display()
        )),
        Some(w) => match w.iter().find(|w| !known(w)) {
            Some(other) => Err(format!(
                "{} grants access to {other}; {fix}",
                path.display()
            )),
            None => Ok(()),
        },
    }
}

/// What lets a user other than root replace the Unix service binary: `chain` is the binary and
/// its parent directories with their [`Facts`]. `None` when only root can. The mode of a link
/// says nothing, so only its owner counts: what it leads to belongs in the chain.
pub fn judge_service_binary(chain: &[(PathBuf, Facts)]) -> Option<String> {
    let found: Vec<String> = chain
        .iter()
        .filter_map(|(path, facts)| {
            let path = path.display();
            match (&facts.owner, &facts.writers) {
                (Some(owner), _) if owner != "0" => Some(format!("{path} is owned by uid {owner}")),
                (_, Some(writers)) if !facts.link && !writers.is_empty() => {
                    Some(format!("{path} is writable by {}", writers.join(" and ")))
                }
                _ => None,
            }
        })
        .collect();
    (!found.is_empty()).then(|| found.join("; "))
}

const LINKS_MAX: usize = 40;

/// Every directory entry the OS uses to find `path`, starting `depth` entries above its end: a
/// link is followed by the entries of its target, as the OS walks them.
fn looked_up(path: &Path, depth: usize) -> Vec<PathBuf> {
    let parts: Vec<_> = path.components().collect();
    let (above, below) = parts.split_at(parts.len().saturating_sub(depth));
    let mut at: PathBuf = above.iter().collect();
    if !above.is_empty() {
        at = std::fs::canonicalize(&at).unwrap_or(at);
    }
    let mut left: VecDeque<PathBuf> = below.iter().map(PathBuf::from).collect();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut links = 0;
    while let Some(next) = left.pop_front() {
        match next.to_str() {
            Some(".") => continue,
            Some("..") => {
                at.pop();
                continue;
            }
            _ => {}
        }
        let entry = at.join(&next);
        if !seen.contains(&entry) {
            seen.push(entry.clone());
        }
        match std::fs::read_link(&entry) {
            Ok(target) if links < LINKS_MAX => {
                links += 1;
                for part in target.components().rev() {
                    left.push_front(PathBuf::from(part.as_os_str()));
                }
            }
            _ => at = entry,
        }
    }
    seen
}

/// [`judge_service_binary`] of the last `depth` entries of the path `binary` and of everything
/// the links among them lead to; an entry that cannot be read is skipped.
pub fn service_binary_problem(binary: &Path, depth: usize) -> Option<String> {
    let chain: Vec<(PathBuf, Facts)> = looked_up(binary, depth)
        .into_iter()
        .filter_map(|p| {
            let facts = facts(&p).ok()?;
            Some((p, facts))
        })
        .collect();
    judge_service_binary(&chain)
}
