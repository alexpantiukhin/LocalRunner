//! Program requirements (`name`, `name@0.6`, `name>=0.6`) and program versions.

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
    pub fn parse(_text: &str) -> Option<Version> {
        None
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

impl ProgramReq {
    /// Reads a requirement; the error names what is wrong.
    pub fn parse(text: &str) -> Result<ProgramReq, String> {
        Ok(ProgramReq {
            name: text.to_string(),
            constraint: Constraint::Any,
        })
    }
}

/// The index in `versions` (in the runner's order) of the version a job gets for the
/// requirements of one program: the newest one that satisfies all of them, or the first one
/// when none of them constrains the version. `None` when no version satisfies them.
pub fn choose(_reqs: &[ProgramReq], _versions: &[Version]) -> Option<usize> {
    None
}
