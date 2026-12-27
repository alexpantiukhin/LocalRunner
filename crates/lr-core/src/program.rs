//! Program requirements (`name`, `name@0.6`, `name>=0.6`) and program versions.

use std::collections::{BTreeMap, BTreeSet};

/// A version of one to four numeric parts; missing parts are zero.
#[derive(Debug, Clone, Copy)]
pub struct Version {
    parts: [u64; 4],
    len: usize,
}

/// What a requirement asks of the version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Constraint {
    /// Any version, or none declared.
    Any,
    /// The version starts with these parts.
    Prefix(Version),
    /// The version is this one or newer.
    AtLeast(Version),
}

/// One program requirement of a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramReq {
    /// Program name.
    pub name: String,
    /// Version constraint.
    pub constraint: Constraint,
}

impl Version {
    /// Reads `1`, `1.2`, `1.2.3` or `1.2.3.4`.
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = [0u64; 4];
        let mut len = 0;
        for part in text.split('.') {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *parts.get_mut(len)? = part.parse().ok()?;
            len += 1;
        }
        Some(Version { parts, len })
    }

    fn starts_with(&self, prefix: &Version) -> bool {
        self.parts[..prefix.len] == prefix.parts[..prefix.len]
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Version) -> bool {
        self.parts == other.parts
    }
}

impl Eq for Version {}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Version) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Version) -> std::cmp::Ordering {
        self.parts.cmp(&other.parts)
    }
}

impl Constraint {
    fn allows(&self, version: &Version) -> bool {
        match self {
            Constraint::Any => true,
            Constraint::Prefix(prefix) => version.starts_with(prefix),
            Constraint::AtLeast(least) => version >= least,
        }
    }
}

impl ProgramReq {
    /// Reads a requirement; the error names what is wrong.
    pub fn parse(text: &str) -> Result<ProgramReq, String> {
        let Some(at) = text.find(['@', '>', '=']) else {
            if text.is_empty() {
                return Err("a program name must not be empty".into());
            }
            return Ok(ProgramReq::any(text));
        };
        let (name, rest) = text.split_at(at);
        let invalid = || {
            format!(
                "invalid program requirement `{text}`: write `name`, `name@1.2` or `name>=1.2` with a version of one to four numbers"
            )
        };
        if name.is_empty() || name.trim() != name {
            return Err(invalid());
        }
        let constraint = if let Some(v) = rest.strip_prefix('@') {
            Version::parse(v).map(Constraint::Prefix)
        } else {
            rest.strip_prefix(">=")
                .and_then(Version::parse)
                .map(Constraint::AtLeast)
        };
        Ok(ProgramReq {
            name: name.to_string(),
            constraint: constraint.ok_or_else(invalid)?,
        })
    }

    fn any(name: &str) -> ProgramReq {
        ProgramReq {
            name: name.to_string(),
            constraint: Constraint::Any,
        }
    }

    /// The requirement of a text that travelled here already validated; anything else is a
    /// plain program name.
    fn read(text: &str) -> ProgramReq {
        ProgramReq::parse(text).unwrap_or_else(|_| ProgramReq::any(text))
    }
}

/// The index in `versions` (in the runner's order) of the version a job gets for the
/// requirements of one program: the newest one that satisfies all of them, or the first one
/// when none of them constrains the version. `None` when no version satisfies them.
pub fn choose(reqs: &[ProgramReq], versions: &[Version]) -> Option<usize> {
    if reqs.iter().all(|r| r.constraint == Constraint::Any) {
        return Some(0);
    }
    versions
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, v)| reqs.iter().all(|r| r.constraint.allows(v)))
        .max_by_key(|(_, v)| **v)
        .map(|(i, _)| i)
}

fn offers(
    reqs: &[ProgramReq],
    name: &str,
    programs: &BTreeSet<String>,
    versions: &BTreeMap<String, Vec<String>>,
) -> bool {
    let declared: Vec<Version> = versions
        .get(name)
        .into_iter()
        .flatten()
        .filter_map(|v| Version::parse(v))
        .collect();
    programs.contains(name) && choose(reqs, &declared).is_some()
}

/// Whether a runner with these programs meets the requirement `wanted`.
pub(crate) fn meets(
    wanted: &str,
    programs: &BTreeSet<String>,
    versions: &BTreeMap<String, Vec<String>>,
) -> bool {
    let req = ProgramReq::read(wanted);
    let name = req.name.clone();
    offers(&[req], &name, programs, versions)
}

/// The programs a runner does not offer for the requirements `wanted`, one entry per program in
/// the order first named: the requirements as written, and the versions the runner has (`None`
/// when it does not have the program).
pub(crate) fn unmet<'a>(
    wanted: impl Iterator<Item = &'a str>,
    programs: &BTreeSet<String>,
    versions: &BTreeMap<String, Vec<String>>,
) -> Vec<(String, Option<Vec<String>>)> {
    let mut by_name: Vec<(Vec<&str>, Vec<ProgramReq>)> = Vec::new();
    for text in wanted {
        let req = ProgramReq::read(text);
        match by_name.iter_mut().find(|(_, r)| r[0].name == req.name) {
            Some((texts, reqs)) => {
                texts.push(text);
                reqs.push(req);
            }
            None => by_name.push((vec![text], vec![req])),
        }
    }
    by_name
        .into_iter()
        .filter(|(_, reqs)| !offers(reqs, &reqs[0].name, programs, versions))
        .map(|(texts, reqs)| {
            let name = &reqs[0].name;
            let has = programs
                .contains(name)
                .then(|| versions.get(name).cloned().unwrap_or_default());
            (texts.join(", "), has)
        })
        .collect()
}
