//! The profiles of a project as a table, with the values the hub sets over them.

use crate::commands::profile_summary::ArgSummary;
use lr_core::{Amount, LayerFile, Profile, ProfileFile, ResourceLayer};

/// One resource of one profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Cell {
    /// The value in force.
    pub value: Option<u64>,
    /// The value of the repository.
    pub repo: Option<u64>,
    /// Whether the hub sets the value.
    pub hub: bool,
    /// The formula of `speed` the hub sets; `value` is its result at speed 1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub formula: Option<String>,
}

/// Whether the runners of the hub can take a profile.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Fits {
    /// `None` when it could not be checked.
    pub ok: Option<bool>,
    /// The runners that fit, as `broker/runner`.
    pub runners: Vec<String>,
    /// Why none fits, or why it was not checked.
    pub reason: Option<String>,
}

/// One profile of the table.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProfileRow {
    /// Profile name.
    pub name: String,
    /// `command`, `N steps` or `zone steps`.
    pub runs: String,
    /// Job timeout in seconds.
    pub timeout_s: Cell,
    /// Memory in MB.
    pub mem_mb: Cell,
    /// CPU count.
    pub cpu: Cell,
    /// Disk in MB.
    pub disk_mb: Cell,
    /// Zones the profile may run in.
    pub zones: Vec<String>,
    /// Tags.
    pub tags: Vec<String>,
    /// Arguments.
    pub args: Vec<ArgSummary>,
    /// The runners that suit it, once asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fits: Option<Fits>,
    /// Why the profile cannot be used.
    pub error: Option<String>,
}

/// The values of one numeric column a filter lets through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    /// The profile has no value.
    Unset,
    /// A value from the first to the second, both included.
    Within(u64, u64),
}

impl Span {
    /// Parses `N`, `A..B`, `A..`, `..B` or `-`; `number` reads one value.
    pub fn parse(text: &str, number: fn(&str) -> Result<u64, String>) -> Result<Span, String> {
        let bad = || format!("`{text}` is not a value, a range A..B, A.. or ..B, or - for none");
        let one = |t: &str| number(t).map_err(|e| format!("{}: {e}", bad()));
        if text == "-" {
            return Ok(Span::Unset);
        }
        let Some((low, high)) = text.split_once("..") else {
            return one(text).map(|n| Span::Within(n, n));
        };
        if low.is_empty() && high.is_empty() {
            return Err(bad());
        }
        let or = |t: &str, open: u64| match t.is_empty() {
            true => Ok(open),
            false => one(t),
        };
        match (or(low, 0)?, or(high, u64::MAX)?) {
            (low, high) if low <= high => Ok(Span::Within(low, high)),
            _ => Err(bad()),
        }
    }

    fn has(self, cell: &Cell) -> bool {
        match (self, cell.value) {
            (Span::Unset, value) => value.is_none(),
            (Span::Within(low, high), Some(value)) => (low..=high).contains(&value),
            (Span::Within(..), None) => false,
        }
    }
}

/// Which rows of the table are shown; an unset field does not narrow it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RowFilter {
    /// Part of the profile name, in any case.
    pub name: Option<String>,
    /// Memory in MB.
    pub mem_mb: Option<Span>,
    /// CPU count.
    pub cpu: Option<Span>,
    /// Job timeout in seconds.
    pub timeout_s: Option<Span>,
    /// Disk in MB.
    pub disk_mb: Option<Span>,
    /// A zone the profile may run in.
    pub zone: Option<lr_core::Zone>,
    /// Part of a tag, in any case.
    pub tag: Option<String>,
}

impl RowFilter {
    /// Whether `row` passes every field. A profile that cannot be used has only its name.
    pub fn shows(&self, row: &ProfileRow) -> bool {
        let part =
            |text: &str, wanted: &String| text.to_lowercase().contains(&wanted.to_lowercase());
        let columns = [
            (self.mem_mb, &row.mem_mb),
            (self.cpu, &row.cpu),
            (self.timeout_s, &row.timeout_s),
            (self.disk_mb, &row.disk_mb),
        ];
        let by_name_only = RowFilter {
            name: self.name.clone(),
            ..RowFilter::default()
        };
        self.name.as_ref().is_none_or(|n| part(&row.name, n))
            && (row.error.is_none() || *self == by_name_only)
            && columns
                .iter()
                .all(|(span, cell)| span.is_none_or(|s| s.has(cell)))
            && self
                .zone
                .is_none_or(|z| row.zones.iter().any(|own| own == z.as_str()))
            && self
                .tag
                .as_ref()
                .is_none_or(|t| row.tags.iter().any(|own| part(own, t)))
    }
}

/// The rows of `file` under `layer`, by name.
pub fn rows(file: &ProfileFile, layer: Option<&LayerFile>) -> Vec<ProfileRow> {
    let mut out: Vec<ProfileRow> = file
        .profiles
        .iter()
        .map(|p| row(p, layer.and_then(|l| l.profiles.get(&p.name))))
        .collect();
    out.extend(file.broken.iter().map(|b| ProfileRow {
        name: b.name.clone(),
        runs: String::new(),
        timeout_s: Cell::default(),
        mem_mb: Cell::default(),
        cpu: Cell::default(),
        disk_mb: Cell::default(),
        zones: Vec::new(),
        tags: Vec::new(),
        args: Vec::new(),
        fits: None,
        error: Some(b.error.to_string()),
    }));
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn cell(repo: Option<u64>, hub: Option<u64>) -> Cell {
    Cell {
        value: hub.or(repo),
        repo,
        hub: hub.is_some(),
        formula: None,
    }
}

fn amount_cell(repo: Option<u64>, set: Option<&Amount>) -> Cell {
    Cell {
        formula: set.and_then(Amount::formula).map(str::to_string),
        ..cell(repo, set.and_then(Amount::base))
    }
}

fn row(p: &Profile, layer: Option<&ResourceLayer>) -> ProfileRow {
    let set = layer.cloned().unwrap_or_default();
    let declared = p.timeout_s.or(Some(p.job_timeout_s()).filter(|t| *t > 0));
    ProfileRow {
        name: p.name.clone(),
        runs: match (p.common, p.from_command) {
            (false, _) => "zone steps".into(),
            (true, true) => "command".into(),
            (true, false) => format!("{} steps", p.steps.len()),
        },
        timeout_s: amount_cell(declared, set.timeout_s.as_ref()),
        mem_mb: cell(p.mem_mb, set.mem_mb),
        cpu: amount_cell(p.cpu.map(u64::from), set.cpu.as_ref()),
        disk_mb: cell(p.disk_mb, set.disk_mb),
        zones: lr_core::effective_zones(p)
            .iter()
            .map(ToString::to_string)
            .collect(),
        tags: p.tags.clone(),
        args: p.args.iter().map(|a| ArgSummary::of(p, a)).collect(),
        fits: None,
        error: None,
    }
}

fn shown(cell: &Cell) -> String {
    let number = |v: Option<u64>| v.map_or_else(|| "-".to_string(), |v| v.to_string());
    match (cell.hub, &cell.formula) {
        (true, Some(formula)) => format!(
            "{formula} = {} hub ({})",
            number(cell.value),
            number(cell.repo)
        ),
        (true, None) => format!("{} hub ({})", number(cell.value), number(cell.repo)),
        (false, _) => number(cell.value),
    }
}

/// The rows a layer alone gives, for a project whose folder is not there.
pub fn layer_rows(layer: &LayerFile) -> Vec<ProfileRow> {
    let alone = |hub: Option<u64>| cell(None, hub);
    layer
        .profiles
        .iter()
        .map(|(name, set)| ProfileRow {
            name: name.clone(),
            runs: String::new(),
            timeout_s: amount_cell(None, set.timeout_s.as_ref()),
            mem_mb: alone(set.mem_mb),
            cpu: amount_cell(None, set.cpu.as_ref()),
            disk_mb: alone(set.disk_mb),
            zones: Vec::new(),
            tags: Vec::new(),
            args: Vec::new(),
            fits: None,
            error: None,
        })
        .collect()
}

fn arguments(row: &ProfileRow) -> String {
    let marked = |a: &ArgSummary| match a.required {
        true => format!("{}*", a.name),
        false => a.name.clone(),
    };
    row.args.iter().map(marked).collect::<Vec<_>>().join(", ")
}

fn runners(row: &ProfileRow) -> String {
    match &row.fits {
        None => "-".into(),
        Some(fits) => match fits.ok {
            Some(true) => fits.runners.join(","),
            Some(false) => "none".into(),
            None => "not checked".into(),
        },
    }
}

/// The rows as aligned text, then why a profile has no runner.
pub fn text(rows: &[ProfileRow]) -> String {
    let head = [
        "PROFILE",
        "RUNS",
        "MEM_MB",
        "CPU",
        "TIMEOUT_S",
        "DISK_MB",
        "ZONES",
        "TAGS",
        "ARGS",
        "RUNNERS",
    ];
    let mut table: Vec<Vec<String>> = vec![head.map(str::to_string).to_vec()];
    table.extend(rows.iter().map(|r| match &r.error {
        Some(error) => vec![r.name.clone(), error.clone()],
        None => vec![
            r.name.clone(),
            r.runs.clone(),
            shown(&r.mem_mb),
            shown(&r.cpu),
            shown(&r.timeout_s),
            shown(&r.disk_mb),
            r.zones.join(","),
            r.tags.join(","),
            arguments(r),
            runners(r),
        ],
    }));
    let width = |column: usize| {
        table
            .iter()
            .filter(|row| row.len() == head.len())
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..head.len()).map(width).collect();
    let reasons = rows.iter().filter_map(|r| {
        let fits = r.fits.as_ref().filter(|f| f.ok != Some(true))?;
        let reason = fits.reason.as_ref()?.replace('\n', "; ");
        Some(format!("{}: {reason}", r.name))
    });
    table
        .iter()
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(i, v)| match i + 1 < row.len() {
                    true => format!("{v:<w$}", w = widths[i]),
                    false => v.clone(),
                })
                .collect();
            line.join("  ").trim_end().to_string()
        })
        .chain(reasons)
        .collect::<Vec<_>>()
        .join("\n")
}
