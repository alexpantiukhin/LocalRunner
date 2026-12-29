//! `submit --dry-run`: what the hub found out about an order it did not place.

use crate::needs_rows::masked_value;
use lr_core::{Program, Requirements};
use lr_obs::Redactor;
use lr_proto::{DryRunRunner, DryRunVerdict, OrderSpec};
use serde_json::json;
use std::collections::BTreeMap;

/// The exit code of a dry run: 0 when the order would be taken or would wait for a broker, 1
/// when intake would refuse it.
pub fn exit_code(verdict: &DryRunVerdict) -> i32 {
    match verdict {
        DryRunVerdict::Refused { .. } => 1,
        _ => 0,
    }
}

fn verdict_line(verdict: &DryRunVerdict) -> String {
    match verdict {
        DryRunVerdict::Accepted { broker } => {
            format!("verdict: accepted; the order would go to broker {broker}")
        }
        DryRunVerdict::Waits { reason } => {
            format!("verdict: accepted, would wait in the hub outbox: {reason}")
        }
        DryRunVerdict::Refused { code, detail } => format!("verdict: refused ({code}): {detail}"),
    }
}

fn list(items: impl IntoIterator<Item = String>) -> String {
    let all: Vec<String> = items.into_iter().collect();
    match all.is_empty() {
        true => "none".to_string(),
        false => all.join(", "),
    }
}

/// What the order claims from a runner, as one line.
pub fn claims_line(r: &Requirements) -> String {
    let zones = r.zones.as_ref().map(|z| z.iter().map(|z| z.to_string()));
    format!(
        "claims: memory {} MB, cpu {}, disk {} MB, timeout {} s; platform {}; tags {}; programs {}; secrets {}; zones {}",
        r.mem_mb,
        r.cpu,
        r.disk_mb,
        r.timeout_s,
        r.platform.as_deref().unwrap_or("any"),
        list(r.tags.iter().cloned()),
        list(r.programs.iter().map(|p| p.name.clone())),
        list(r.secrets.iter().cloned()),
        zones.map_or("any".to_string(), list),
    )
}

fn own_programs(spec: &OrderSpec) -> BTreeMap<String, Vec<String>> {
    let names = |own: &[Program]| own.iter().map(|p| p.name.clone()).collect();
    spec.variants
        .iter()
        .filter_map(|v| Some((v.name.clone(), names(v.programs.as_deref()?))))
        .collect()
}

/// `spec` as it may be printed: the values of arguments under a sensitive name hidden, also
/// where a command repeats them.
pub fn masked(spec: &OrderSpec, redactor: &Redactor) -> OrderSpec {
    let mut shown = spec.clone();
    for (name, value) in &mut shown.args {
        let masked = masked_value(redactor, name, value);
        if masked != *value && !value.is_empty() {
            for step in &mut shown.steps {
                step.command = step.command.replace(value.as_str(), &masked);
            }
            *value = masked;
        }
    }
    shown
}

/// The lines of a dry run, with the values the redactor masks hidden.
pub fn lines(
    spec: &OrderSpec,
    verdict: &DryRunVerdict,
    runners: &[DryRunRunner],
    warnings: &[String],
    redactor: &Redactor,
) -> Vec<String> {
    let mut out = vec!["dry run: nothing was queued and no job id was taken".to_string()];
    out.push(format!("profile: {}", spec.profile));
    let args = list(spec.args.iter().map(|(n, v)| format!("{n}={v}")));
    out.push(format!("arguments: {args}"));
    out.push("steps:".to_string());
    for s in &spec.steps {
        out.push(format!(
            "  {}: {} (timeout {} s{})",
            s.name,
            s.command,
            s.timeout_s,
            if s.continue_on_failure {
                ", continues on failure"
            } else {
                ""
            }
        ));
    }
    out.push(claims_line(&spec.requirements));
    for (name, own) in own_programs(spec) {
        out.push(format!("  variant {name}: programs {}", list(own)));
    }
    out.push("runners:".to_string());
    if runners.is_empty() {
        out.push("  none: no broker is connected".to_string());
    }
    for r in runners {
        let who = match &r.runner {
            Some(name) => format!("{}:{name}", r.broker),
            None => format!("broker {}", r.broker),
        };
        out.push(match (r.fits, &r.runner, r.note.as_str()) {
            (false, None, "no answer") => format!("  {who}: no answer"),
            (true, ..) => format!("  {who}: fits: {}", r.note),
            (false, ..) => format!("  {who}: does not fit: {}", r.note),
        });
    }
    out.extend(warnings.iter().map(|w| format!("  {w}")));
    out.push(verdict_line(verdict));
    out.into_iter().map(|l| redactor.redact_text(&l)).collect()
}

/// The document of `submit --dry-run --json`.
pub fn document(
    spec: &OrderSpec,
    verdict: &DryRunVerdict,
    runners: &[DryRunRunner],
    warnings: &[String],
) -> serde_json::Value {
    json!({
        "dry_run": true,
        "profile": spec.profile,
        "args": spec.args.iter().map(|(n, v)| json!({ "name": n, "value": v })).collect::<Vec<_>>(),
        "steps": spec.steps.iter().map(|s| json!({
            "name": s.name,
            "command": s.command,
            "timeout_s": s.timeout_s,
            "continue_on_failure": s.continue_on_failure,
        })).collect::<Vec<_>>(),
        "claims": {
            "mem_mb": spec.requirements.mem_mb,
            "cpu": spec.requirements.cpu,
            "disk_mb": spec.requirements.disk_mb,
            "timeout_s": spec.requirements.timeout_s,
            "platform": spec.requirements.platform,
            "programs": spec.requirements.programs.iter().map(|p| &p.name).collect::<Vec<_>>(),
            "variant_programs": own_programs(spec),
            "tags": spec.requirements.tags,
            "secrets": spec.requirements.secrets,
        },
        "runners": runners,
        "warnings": warnings,
        "verdict": verdict,
        "accepted": exit_code(verdict) == 0,
    })
}
