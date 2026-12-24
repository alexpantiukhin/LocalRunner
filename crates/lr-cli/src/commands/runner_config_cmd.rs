//! `runner config <name> [--diff]`: which `runner.toml` a runner reads and how its own copy
//! differs from the template.

use crate::paths::Layout;
use crate::runner_file;

/// The `runner.toml` the runner `name` reads: its path, whether it is the file it was started
/// with, its own copy or the template, and the file.
pub fn show(layout: &Layout, name: &str) -> Result<String, String> {
    crate::runner_config::check_runner_name(name)?;
    let path = runner_file::in_use(layout, name)?
        .ok_or_else(|| format!("runner {name} has no runner.toml: run `localrunner init`"))?;
    let kind = runner_file::describe(layout, name, &path);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(format!("# {}\n# {kind}\n{text}", path.display()))
}

/// The lines in which the own copy of runner `name`, or the file it was started with, differs
/// from the template (`-` only in the template, `+` only in the other file).
pub fn diff(layout: &Layout, name: &str) -> Result<String, String> {
    crate::runner_config::check_runner_name(name)?;
    let started = runner_file::started_with(layout, name)?;
    let copy = layout.runner_dir(name).join("runner.toml");
    let no_copy = started.is_none() && !copy.exists();
    let own = started.unwrap_or(copy);
    let template = layout.config_file("runner.toml");
    if no_copy {
        return Ok(format!(
            "runner {name} has no own copy: it reads the template {}",
            template.display()
        ));
    }
    let read = |p: &std::path::Path| {
        std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
    };
    let (mine, base) = (read(&own)?, read(&template)?);
    Ok(lines_diff(&base, &mine, &template, &own))
}

fn lines_diff(base: &str, mine: &str, template: &std::path::Path, own: &std::path::Path) -> String {
    let significant = |t: &str| -> Vec<String> {
        t.lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .map(String::from)
            .collect()
    };
    let (base, mine) = (significant(base), significant(mine));
    let mut out = vec![
        format!("--- {}", template.display()),
        format!("+++ {}", own.display()),
    ];
    out.extend(
        base.iter()
            .filter(|l| !mine.contains(l))
            .map(|l| format!("-{l}")),
    );
    out.extend(
        mine.iter()
            .filter(|l| !base.contains(l))
            .map(|l| format!("+{l}")),
    );
    if out.len() == 2 {
        out.push("no differences".into());
    }
    out.join("\n")
}
