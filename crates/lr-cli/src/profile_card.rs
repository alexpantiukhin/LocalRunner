//! The rows of the `Details` tab of the profile card, in the order and with the labels of the job
//! card.

use crate::needs_rows::needs_rows;
use crate::profiles_view::{Cell, ProfileRow};
use lr_core::{listed_platforms, resolve_for_platform, Profile, Requirements};
use lr_proto::{CardRow, CardTone, JobNeeds};

/// What an order asks for besides its arguments.
pub(crate) fn needs_of(requirements: Requirements) -> JobNeeds {
    JobNeeds {
        requirements,
        args: Default::default(),
        bound_args: Vec::new(),
        zones_default: false,
        ran_with: None,
    }
}

fn plain(label: &str, value: impl Into<String>) -> CardRow {
    CardRow::new(label, value, CardTone::Plain)
}

/// The rows of the section `Description`.
pub fn described(project: &str, profile: Option<&Profile>) -> Vec<CardRow> {
    let mut rows = vec![plain("Project", project)];
    if let Some(p) = profile {
        if !p.labels.is_empty() {
            rows.push(plain("Profile labels", p.labels.join(", ")));
        }
        if let Some(full) = &p.full {
            rows.push(plain("Full run", format!("the profile {full}")));
        }
        if p.retry_on_disk {
            rows.push(plain("Full disk", "a run stopped by it is made again"));
        }
    }
    rows
}

/// The value of one resource with its source; `asked` is what an order asks for, which the
/// steps can raise above the value of the profile.
fn sourced(cell: &Cell, asked: Option<u64>, flag: Option<&str>) -> Option<String> {
    let Some(value) = cell.value else {
        return match (asked.filter(|n| *n > 0), flag) {
            (Some(asked), _) => Some(format!("{asked} (repository, the largest of the steps)")),
            (None, Some(flag)) => Some(format!("given by the run ({flag})")),
            (None, None) => None,
        };
    };
    let shown = match &cell.formula {
        Some(formula) => format!("{formula} = {value}"),
        None => value.to_string(),
    };
    let source = match (cell.hub, cell.repo) {
        (true, Some(repo)) => format!("hub; repository: {repo}"),
        (true, None) => "hub; the repository sets none".to_string(),
        (false, _) => "repository".to_string(),
    };
    Some(match asked.filter(|n| *n > value) {
        Some(asked) => {
            format!("{asked} (the largest of the steps; the profile: {shown}, {source})")
        }
        None => format!("{shown} ({source})"),
    })
}

/// The rows of the section `Requested`; without the profile only the values the hub holds.
pub fn requested(row: &ProfileRow, profile: Option<&Profile>) -> Vec<CardRow> {
    if row.error.is_some() {
        return Vec::new();
    }
    let needs = profile.and_then(|p| Requirements::from_profile(p, None).ok());
    let flags = |flag: &'static str| profile.map(|_| flag);
    let resources = [
        ("timeout_s", &row.timeout_s, None, flags("--timeout")),
        (
            "mem_mb",
            &row.mem_mb,
            needs.as_ref().map(|r| r.mem_mb),
            flags("--mem"),
        ),
        (
            "cpu",
            &row.cpu,
            needs.as_ref().map(|r| u64::from(r.cpu)),
            flags("--cpu"),
        ),
        (
            "disk_mb",
            &row.disk_mb,
            needs.as_ref().map(|r| r.disk_mb),
            None,
        ),
    ];
    let mut rows = Vec::new();
    let platforms = profile.map_or_else(Vec::new, listed_platforms);
    if !platforms.is_empty() {
        rows.push(plain("platform", platforms.join(" or ")));
    }
    for (label, cell, asked, flag) in resources {
        let Some(text) = sourced(cell, asked, flag) else {
            continue;
        };
        rows.push(plain(label, text));
        rows.extend(profile.into_iter().flat_map(|p| on_platforms(p, label)));
    }
    let Some(needs) = needs else {
        return rows;
    };
    let known = ["timeout_s", "mem_mb", "cpu", "disk_mb"];
    let env = needs.env.iter().cloned().collect::<Vec<_>>().join(", ");
    let alone = profile.is_some_and(|p| p.exclusive_dir) && needs.exclusive_dir.is_none();
    rows.extend(
        needs_rows(&needs_of(needs))
            .into_iter()
            .filter(|r| !known.contains(&r.label.as_str())),
    );
    if alone {
        rows.push(plain("exclusive_dir", "one order per directory at a time"));
    }
    if !env.is_empty() {
        rows.push(plain("environment", env));
    }
    rows
}

/// The values of `label` the platform sections change.
fn on_platforms(p: &Profile, label: &str) -> Vec<CardRow> {
    let value = |p: &Profile| match label {
        "timeout_s" => p.timeout_s,
        "mem_mb" => p.mem_mb,
        "cpu" => p.cpu.map(u64::from),
        _ => p.disk_mb,
    };
    let own = |platform: &String| {
        let resolved = resolve_for_platform(p, platform).ok()?;
        let changed = value(&resolved).filter(|v| Some(*v) != value(p))?;
        Some(plain("", format!("on {platform}: {changed} (repository)")))
    };
    p.platform_overrides.keys().filter_map(own).collect()
}
