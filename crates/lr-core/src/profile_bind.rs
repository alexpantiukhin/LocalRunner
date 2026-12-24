use crate::error::ProfileError;
use crate::profile::StepSpec;
use crate::profile_args::{full_match, ArgSpec};
use std::collections::BTreeMap;

type Values = BTreeMap<String, String>;

fn args_err(text: impl Into<String>) -> ProfileError {
    ProfileError::Args(text.into())
}

/// Fills the `{name}` and `{? ... }` placeholders of every step command with the values the
/// submitter gave (or the declared defaults). A profile without declared arguments is left
/// alone, and braces that are not a declared argument stay as written.
pub fn bind_args(
    steps: &mut [StepSpec],
    specs: &[ArgSpec],
    given: &[(String, String)],
) -> Result<(), ProfileError> {
    let values = resolve(specs, given)?;
    if specs.is_empty() {
        return Ok(());
    }
    let commands: Vec<String> = steps.iter().map(|s| s.command.clone()).collect();
    for step in steps {
        step.command = render_top(&step.command, specs, &values, &commands)?;
    }
    Ok(())
}

/// The value of every declared argument that has one (given or default), in declared order;
/// the values of a `many` argument are joined with its `join`.
pub fn bound_values(
    specs: &[ArgSpec],
    given: &[(String, String)],
) -> Result<Vec<(String, String)>, ProfileError> {
    let mut values = resolve(specs, given)?;
    Ok(specs
        .iter()
        .filter_map(|s| values.remove_entry(&s.name))
        .collect())
}

/// Like [`bind_args`] for `profile check`: nothing is given (`all_given` false) or every
/// argument is given a sample value (the first of `one_of`, else the default, else `<name>`).
/// Samples are not checked against `one_of` or `pattern`.
pub fn preview_args(
    steps: &mut [StepSpec],
    specs: &[ArgSpec],
    all_given: bool,
) -> Result<(), ProfileError> {
    let values = if all_given {
        specs
            .iter()
            .map(|s| {
                let v = (s.one_of.as_ref().and_then(|l| l.first().cloned()))
                    .or_else(|| s.default.clone())
                    .unwrap_or_else(|| format!("<{}>", s.name));
                (s.name.clone(), v)
            })
            .collect()
    } else {
        resolve(specs, &[])?
    };
    let commands: Vec<String> = steps.iter().map(|s| s.command.clone()).collect();
    for step in steps {
        step.command = render_top(&step.command, specs, &values, &commands)?;
    }
    Ok(())
}

fn resolve(specs: &[ArgSpec], given: &[(String, String)]) -> Result<Values, ProfileError> {
    let mut by_name: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, value) in given {
        let Some(spec) = specs.iter().find(|s| &s.name == name) else {
            return Err(args_err(format!(
                "unknown argument `{name}`; the profile declares: {}",
                crate::profile_args::declared_list(specs)
            )));
        };
        if value.is_empty() {
            continue;
        }
        check_value(spec, value)?;
        by_name.entry(&spec.name).or_default().push(value);
    }
    let mut out = Values::new();
    for spec in specs {
        match by_name.get(spec.name.as_str()) {
            Some(list) if list.len() > 1 && !spec.many => {
                return Err(args_err(format!(
                    "argument `{}` was given {} times but is not declared with many = true",
                    spec.name,
                    list.len()
                )))
            }
            Some(list) => {
                out.insert(spec.name.clone(), list.join(&spec.join));
            }
            None => {
                if let Some(d) = &spec.default {
                    out.insert(spec.name.clone(), d.clone());
                }
            }
        }
    }
    Ok(out)
}

fn check_value(spec: &ArgSpec, value: &str) -> Result<(), ProfileError> {
    if let Some(list) = &spec.one_of {
        if !list.iter().any(|v| v == value) {
            return Err(args_err(format!(
                "argument `{}`: `{value}` is not one of: {}",
                spec.name,
                list.join(", ")
            )));
        }
    }
    if let Some(p) = &spec.pattern {
        let re = full_match(p).map_err(|e| args_err(format!("argument `{}`: {e}", spec.name)))?;
        if !re.is_match(value) {
            return Err(args_err(format!(
                "argument `{}`: `{value}` does not match `{p}`",
                spec.name
            )));
        }
    }
    Ok(())
}

fn render_top(
    text: &str,
    specs: &[ArgSpec],
    values: &Values,
    commands: &[String],
) -> Result<String, ProfileError> {
    render(text, specs, values).map_err(|name| {
        let commands: Vec<&str> = commands.iter().map(String::as_str).collect();
        args_err(format!(
            "argument `{name}` is required: pass --arg {name}=VALUE or declare a default; the profile takes: {}",
            crate::profile_args::declared_list_used(specs, &commands)
        ))
    })
}

fn render(text: &str, specs: &[ArgSpec], values: &Values) -> Result<String, String> {
    let mut out = String::new();
    let mut floor = 0;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        if rest.starts_with("{?") {
            if let Some(end) = matching_close(rest).filter(|e| mentions_arg(&rest[2..*e], specs)) {
                let inner = &rest[2..end];
                let inner = inner.strip_prefix(' ').unwrap_or(inner);
                let after = &rest[end + 1..];
                let mut skip = 0;
                match render(inner, specs, values) {
                    Ok(s) => {
                        out.push_str(&s);
                        floor = out.len();
                    }
                    Err(_) => {
                        if after.is_empty() || after.starts_with(char::is_whitespace) {
                            out.truncate(out.trim_end().len().max(floor));
                            if out.is_empty() {
                                skip = after.len() - after.trim_start().len();
                            }
                        }
                    }
                }
                i += end + 1 + skip;
                continue;
            }
        } else if let Some(body) = rest.strip_prefix('{') {
            if let Some(close) = body.find('}') {
                let name = &body[..close];
                if specs.iter().any(|s| s.name == name) {
                    match values.get(name) {
                        Some(v) => {
                            out.push_str(v);
                            floor = out.len();
                        }
                        None => return Err(name.to_string()),
                    }
                    i += close + 2;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    Ok(out)
}

/// How the commands of a profile use one argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgUse {
    /// A `{name}` outside an optional segment: a missing value makes the command unbindable.
    Always,
    /// `{name}` stands only inside optional segments `{? ...}`: without a value they drop out.
    OptionalOnly,
    /// No command mentions the argument.
    Never,
}

/// How `commands` use the argument `name` of `specs`.
pub fn arg_use(commands: &[&str], specs: &[ArgSpec], name: &str) -> ArgUse {
    let values: Values = specs
        .iter()
        .filter(|s| s.name != name)
        .map(|s| (s.name.clone(), "x".to_string()))
        .collect();
    let plain = commands
        .iter()
        .any(|c| render(c, specs, &values).is_err_and(|n| n == name));
    if plain {
        ArgUse::Always
    } else if commands.iter().any(|c| c.contains(&format!("{{{name}}}"))) {
        ArgUse::OptionalOnly
    } else {
        ArgUse::Never
    }
}

fn mentions_arg(text: &str, specs: &[ArgSpec]) -> bool {
    specs
        .iter()
        .any(|s| text.contains(&format!("{{{}}}", s.name)))
}

fn matching_close(rest: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (at, ch) in rest.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
    }
    None
}
