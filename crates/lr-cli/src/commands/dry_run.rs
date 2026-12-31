//! `submit --dry-run`: what the hub found out about an order it did not place.

use crate::needs_rows::masked_value;
use lr_core::{Program, Requirements, StepSpec};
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
            let steps = shown
                .steps
                .iter_mut()
                .chain(shown.zone_steps.values_mut().flatten())
                .chain(shown.variants.iter_mut().flat_map(|v| v.steps.iter_mut()));
            for step in steps {
                step.command = step.command.replace(value.as_str(), &masked);
            }
            *value = masked;
        }
    }
    shown
}

/// The blocks of steps besides the common one that a runner may get, as `(name, steps)`.
fn other_blocks(spec: &OrderSpec) -> Vec<(String, &[StepSpec])> {
    spec.zone_steps
        .iter()
        .filter(|(_, steps)| **steps != spec.steps)
        .map(|(zone, steps)| (format!("zone {zone}"), steps.as_slice()))
        .chain(
            spec.variants
                .iter()
                .map(|v| (format!("variant {}", v.name), v.steps.as_slice())),
        )
        .collect()
}

fn step_line(s: &StepSpec, redactor: &Redactor) -> String {
    format!(
        "  {}: {} (timeout {} s{})",
        redactor.redact_job_text(&s.name),
        redactor.redact_job_text(&s.command),
        s.timeout_s,
        if s.continue_on_failure {
            ", continues on failure"
        } else {
            ""
        }
    )
}

/// The lines of a dry run, with secret values masked.
pub fn lines(
    spec: &OrderSpec,
    verdict: &DryRunVerdict,
    runners: &[DryRunRunner],
    warnings: &[String],
    redactor: &Redactor,
) -> Vec<String> {
    let shown = |text: String| redactor.redact_text(&text);
    let mut out = vec!["dry run: nothing was queued and no job id was taken".to_string()];
    out.push(shown(format!("profile: {}", spec.profile)));
    let args = list(spec.args.iter().map(|(n, v)| format!("{n}={v}")));
    out.push(shown(format!("arguments: {args}")));
    out.push("steps:".to_string());
    out.extend(spec.steps.iter().map(|s| step_line(s, redactor)));
    let blocks = other_blocks(spec);
    for (name, steps) in &blocks {
        out.push(format!("steps ({}):", redactor.redact_job_text(name)));
        out.extend(steps.iter().map(|s| step_line(s, redactor)));
    }
    out.push(shown(claims_line(&spec.requirements)));
    for (name, own) in own_programs(spec) {
        out.push(shown(format!("  variant {name}: programs {}", list(own))));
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
        let runs = match r.variant.as_deref() {
            Some("common") if !blocks.is_empty() => "; runs the common steps".to_string(),
            Some("common") | None => String::new(),
            Some(block) => format!("; runs the steps of {block}"),
        };
        out.push(shown(match (r.fits, &r.runner, r.note.as_str()) {
            (false, None, "no answer") => format!("  {who}: no answer"),
            (true, ..) => format!("  {who}: fits: {}{runs}", r.note),
            (false, ..) => format!("  {who}: does not fit: {}", r.note),
        }));
    }
    out.extend(warnings.iter().map(|w| shown(format!("  {w}"))));
    out.push(shown(verdict_line(verdict)));
    out
}

fn scrubbed(value: serde_json::Value, redactor: &Redactor) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(s) => Value::String(redactor.redact_text(&s)),
        Value::Array(a) => a.into_iter().map(|v| scrubbed(v, redactor)).collect(),
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (k, scrubbed(v, redactor)))
                .collect(),
        ),
        other => other,
    }
}

fn step_documents(steps: &[StepSpec], redactor: &Redactor) -> Vec<serde_json::Value> {
    steps
        .iter()
        .map(|s| {
            json!({
                "name": redactor.redact_job_text(&s.name),
                "command": redactor.redact_job_text(&s.command),
                "timeout_s": s.timeout_s,
                "continue_on_failure": s.continue_on_failure,
            })
        })
        .collect()
}

/// The document of `submit --dry-run --json`, with secret values masked.
pub fn document(
    spec: &OrderSpec,
    verdict: &DryRunVerdict,
    runners: &[DryRunRunner],
    warnings: &[String],
    redactor: &Redactor,
) -> serde_json::Value {
    let mut out = scrubbed(
        json!({
            "dry_run": true,
            "profile": spec.profile,
            "args": spec.args.iter().map(|(n, v)| json!({ "name": n, "value": v })).collect::<Vec<_>>(),
            "claims": {
                "mem_mb": spec.requirements.mem_mb,
                "cpu": spec.requirements.cpu,
                "disk_mb": spec.requirements.disk_mb,
                "timeout_s": spec.requirements.timeout_s,
                "platform": spec.requirements.platform,
                "programs": spec.requirements.programs.iter().map(|p| &p.name).collect::<Vec<_>>(),
                "variant_programs": own_programs(spec)
                    .into_iter()
                    .map(|(name, programs)| (redactor.redact_job_text(&name), programs))
                    .collect::<BTreeMap<_, _>>(),
                "tags": spec.requirements.tags,
                "secrets": spec.requirements.secrets,
            },
            "runners": runners,
            "warnings": warnings,
            "verdict": verdict,
            "accepted": exit_code(verdict) == 0,
        }),
        redactor,
    );
    out["steps"] = step_documents(&spec.steps, redactor).into();
    out["zone_steps"] = spec
        .zone_steps
        .iter()
        .map(|(zone, steps)| (zone.to_string(), step_documents(steps, redactor).into()))
        .collect::<serde_json::Map<_, _>>()
        .into();
    out["variants"] = spec
        .variants
        .iter()
        .map(|v| {
            json!({
                "name": redactor.redact_job_text(&v.name),
                "steps": step_documents(&v.steps, redactor),
            })
        })
        .collect::<Vec<_>>()
        .into();
    out
}
