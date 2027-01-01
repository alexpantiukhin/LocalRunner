use lr_core::{VariantWhen, Zone};
use lr_obs::Redactor;
use lr_proto::{CardRow, CardTone, JobNeeds};

/// The value of the argument `name` as it may be shown: `***` under a sensitive name, else with
/// the secrets the redactor recognizes masked.
pub fn masked_value(redactor: &Redactor, name: &str, value: &str) -> String {
    if !value.is_empty() && redactor.is_sensitive_field(name) {
        return "***".to_string();
    }
    redactor.redact_text(value)
}

/// Masks the argument values of `n` before anything prints them.
pub fn mask_needs(n: &mut JobNeeds, redactor: &Redactor) {
    for (name, value) in &mut n.args {
        *value = masked_value(redactor, name, value);
    }
    for (name, value) in &mut n.bound_args {
        *value = masked_value(redactor, name, value);
    }
}

fn listed<'a>(items: impl IntoIterator<Item = &'a String>) -> String {
    items
        .into_iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

fn any_of(key: &str, values: &[String]) -> Option<String> {
    (!values.is_empty()).then(|| format!("{key} {}", values.join(" or ")))
}

fn filter_text(w: &VariantWhen) -> String {
    let zones: Vec<String> = w.zones.iter().map(|z| z.as_str().to_string()).collect();
    [
        any_of("zones", &zones),
        any_of("platform", &w.platforms),
        any_of("tags", &w.tags),
        any_of("programs", &w.programs),
        any_of("runners", &w.runners),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ")
}

fn push(rows: &mut Vec<CardRow>, label: &str, value: String) {
    if !value.is_empty() {
        rows.push(CardRow::new(label, value, CardTone::Plain));
    }
}

fn zones_text(n: &JobNeeds) -> String {
    let zones = n.requirements.zones.as_ref();
    let restricted = zones.is_some_and(|z| !Zone::ALL.iter().all(|all| z.contains(all)));
    if n.zones_default && !restricted {
        return "any (default)".into();
    }
    let names: Vec<&str> = zones.into_iter().flatten().map(|z| z.as_str()).collect();
    let names = names.join(", ");
    if n.zones_default {
        format!("{names} (from the profile)")
    } else {
        names
    }
}

/// What a job needs from a runner as rows, in the order of the profile keys, for the CLI and
/// the dashboard alike. A row with an empty value is left out; the arguments are shown as they
/// are in `n` (callers pass it through [`mask_needs`]) and the secrets by name only.
pub fn needs_rows(n: &JobNeeds) -> Vec<CardRow> {
    let r = &n.requirements;
    let mut rows: Vec<CardRow> = Vec::new();
    push(
        &mut rows,
        "platform",
        r.platform.clone().unwrap_or_default(),
    );
    push(&mut rows, "timeout_s", r.timeout_s.to_string());
    push(&mut rows, "mem_mb", r.mem_mb.to_string());
    push(&mut rows, "cpu", r.cpu.to_string());
    if r.disk_mb > 0 {
        push(&mut rows, "disk_mb", r.disk_mb.to_string());
    }
    let programs: Vec<&str> = r.programs.iter().map(|p| p.name.as_str()).collect();
    push(&mut rows, "programs", programs.join(", "));
    for (when, own) in r
        .variant_programs
        .iter()
        .filter_map(|v| Some((filter_text(&v.when), v.programs.as_ref()?)))
    {
        let on = if when.is_empty() { "any runner" } else { &when };
        let names: Vec<&str> = own.iter().map(|p| p.name.as_str()).collect();
        let names = if names.is_empty() {
            "none".to_string()
        } else {
            names.join(", ")
        };
        let labelled = rows.iter().any(|row| row.label == "programs");
        rows.push(CardRow::new(
            if labelled { "" } else { "programs" },
            format!("on {on}: {names}"),
            CardTone::Plain,
        ));
    }
    push(&mut rows, "tags", listed(&r.tags));
    push(&mut rows, "exclusive", listed(&r.exclusive));
    push(
        &mut rows,
        "exclusive_dir",
        r.exclusive_dir.clone().unwrap_or_default(),
    );
    push(&mut rows, "services", listed(&r.services));
    push(&mut rows, "cache", listed(&r.cache));
    push(&mut rows, "commands", listed(&r.commands));
    push(&mut rows, "zones", zones_text(n));
    for (i, (zone, filters)) in r.variant_gate.iter().enumerate() {
        let text: Vec<String> = filters.iter().map(filter_text).collect();
        rows.push(CardRow::new(
            if i == 0 { "variants" } else { "" },
            format!("zone {}: {}", zone.as_str(), text.join("; ")),
            CardTone::Plain,
        ));
    }
    let args: Vec<String> = n.args.iter().map(|(k, v)| format!("{k}={v}")).collect();
    push(&mut rows, "args", args.join(", "));
    if !r.secrets.is_empty() {
        push(
            &mut rows,
            "secrets",
            format!("{} (names only)", listed(&r.secrets)),
        );
    }
    push(&mut rows, "hub values", listed(&r.hub_values));
    if let Some(ran) = &n.ran_with {
        push(
            &mut rows,
            "ran with",
            format!(
                "timeout {} s, cpu {}, speed {}",
                ran.timeout_s,
                ran.cpu,
                lr_core::speed_text(ran.speed_milli)
            ),
        );
    }
    rows
}
