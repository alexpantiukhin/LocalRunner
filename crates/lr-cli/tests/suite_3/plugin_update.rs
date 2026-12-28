use crate::common::TempDir;
use lr_cli::commands::plugin_update::{
    codex_cache_versions, detect, offer_updates_for, outdated, parse_claude_list, parse_codex_list,
    run_updates, update_steps, Agent, Agents, Installed, Selection, Step,
};
use std::cell::RefCell;
use std::path::PathBuf;

const CLAUDE: &str = r#"[
  {"id":"localrunner@al-localrunner","version":"0.12.0","scope":"user","enabled":true},
  {"id":"localrunner@al-localrunner","version":"0.5.0","scope":"project","enabled":true,"projectPath":"D:\\work\\Al.Tabs"},
  {"id":"docker-skills@docker","version":"0.3.1","scope":"user","enabled":true}
]"#;

const CODEX: &str = "Marketplace `al-localrunner`
C:\\x\\marketplace.json

PLUGIN                      STATUS              VERSION  SOURCE
localrunner@al-localrunner  installed, enabled  0.5.0    https://github.com/a/b.git, path `plugin`, ref `main`
other@al-localrunner        available           1.0.0    x

Marketplace `docker`
PLUGIN                STATUS              VERSION  SOURCE
docker-skills@docker  installed, enabled  0.3.1    https://github.com/docker/skills.git
";

#[test]
fn the_localrunner_plugins_of_claude_code_are_read_with_scope_and_project() {
    let found = parse_claude_list(CLAUDE).unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found[0].agent, Agent::Claude);
    assert_eq!(found[0].version, "0.12.0");
    assert_eq!(found[0].scope.as_deref(), Some("user"));
    assert_eq!(found[1].version, "0.5.0");
    assert_eq!(found[1].scope.as_deref(), Some("project"));
    assert_eq!(found[1].project, Some(PathBuf::from("D:\\work\\Al.Tabs")));
    assert!(parse_claude_list("not json").is_err());
}

#[test]
fn the_installed_localrunner_plugin_of_codex_is_read_and_an_available_one_is_not() {
    let found = parse_codex_list(CODEX);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].agent, Agent::Codex);
    assert_eq!(found[0].id, "localrunner@al-localrunner");
    assert_eq!(found[0].version, "0.5.0");
}

#[test]
fn only_a_plugin_older_than_the_new_version_is_outdated() {
    let mut all = parse_claude_list(CLAUDE).unwrap();
    all.extend(parse_codex_list(CODEX));
    let old = outdated(&all, "0.12.0");
    assert_eq!(old.len(), 2, "{old:?}");
    assert!(old.iter().all(|p| p.version == "0.5.0"));
    assert!(outdated(&all, "0.5.0").is_empty());
    assert_eq!(outdated(&all, "0.13.0-rc1").len(), 3);
}

#[test]
fn the_steps_refresh_the_marketplace_then_update_the_plugin_in_its_own_scope() {
    let claude = &parse_claude_list(CLAUDE).unwrap()[1];
    let steps = update_steps(claude);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0].program, "claude");
    assert_eq!(
        steps[0].args,
        ["plugin", "marketplace", "update", "al-localrunner"]
    );
    assert_eq!(
        steps[1].args,
        [
            "plugin",
            "update",
            "localrunner@al-localrunner",
            "--scope",
            "project",
            "--yes"
        ]
    );
    assert_eq!(steps[1].cwd, Some(PathBuf::from("D:\\work\\Al.Tabs")));
    let codex = &parse_codex_list(CODEX)[0];
    let steps = update_steps(codex);
    assert_eq!(
        steps[0].args,
        ["plugin", "marketplace", "upgrade", "al-localrunner"]
    );
    assert_eq!(
        steps[1].args,
        ["plugin", "add", "localrunner@al-localrunner"]
    );
}

struct Fake {
    calls: RefCell<Vec<String>>,
    fail_on: Option<&'static str>,
    missing: Option<&'static str>,
    empty: Option<&'static str>,
}

impl Agents for Fake {
    fn present(&self, program: &str) -> bool {
        self.missing != Some(program)
    }

    fn run(&self, step: &Step) -> Result<String, String> {
        let line = format!("{} {}", step.program, step.args.join(" "));
        self.calls.borrow_mut().push(line.clone());
        if self.fail_on.is_some_and(|f| line.contains(f)) {
            return Err("exit 1".into());
        }
        if self.empty == Some(step.program.as_str()) {
            return Ok(String::new());
        }
        Ok(match line.as_str() {
            "claude plugin list --json" => CLAUDE.to_string(),
            "codex plugin list" => CODEX.to_string(),
            _ => String::new(),
        })
    }
}

#[test]
fn detection_asks_both_agents_and_an_agent_that_is_not_installed_is_skipped() {
    let both = Fake {
        calls: RefCell::new(vec![]),
        fail_on: None,
        missing: None,
        empty: None,
    };
    assert_eq!(detect(&both).len(), 3);
    let none = Fake {
        calls: RefCell::new(vec![]),
        fail_on: Some("list"),
        missing: None,
        empty: None,
    };
    assert!(detect(&none).is_empty());
}

#[test]
fn an_update_runs_its_steps_in_order_and_a_failed_step_is_reported_with_the_command_to_repeat() {
    let found = parse_claude_list(CLAUDE).unwrap();
    let fake = Fake {
        calls: RefCell::new(vec![]),
        fail_on: None,
        missing: None,
        empty: None,
    };
    let report = updated(&fake, &found[1..]);
    assert!(report[0].starts_with("ok"), "{report:?}");
    assert_eq!(fake.calls.borrow().len(), 2);
    let failing = Fake {
        calls: RefCell::new(vec![]),
        fail_on: Some("plugin update"),
        missing: None,
        empty: None,
    };
    let report = updated(&failing, &found[1..]);
    assert!(report[0].starts_with("warn"), "{report:?}");
    assert!(
        report[0].contains("claude plugin update localrunner@al-localrunner"),
        "{report:?}"
    );
}

fn updated(agents: &dyn Agents, copies: &[Installed]) -> Vec<String> {
    let mut lines = Vec::new();
    run_updates(agents, copies, &mut |l| lines.push(l.to_string()));
    lines
}

fn offer_updates(
    agents: &dyn Agents,
    new: &str,
    yes: bool,
    dry_run: bool,
    console: &mut lr_cli::commands::confirm::Console<'_>,
) -> Vec<String> {
    offered(agents, new, (yes, dry_run), None, None, console)
}

fn offered(
    agents: &dyn Agents,
    new: &str,
    (yes, dry_run): (bool, bool),
    selection: Option<&Selection>,
    here: Option<&std::path::Path>,
    console: &mut lr_cli::commands::confirm::Console<'_>,
) -> Vec<String> {
    let mut lines = Vec::new();
    offer_updates_for(
        agents,
        new,
        yes,
        dry_run,
        selection,
        here,
        console,
        &mut |l| lines.push(l.to_string()),
    );
    lines
}

fn console<'a>(
    terminal: bool,
    input: &'a mut std::io::Cursor<Vec<u8>>,
    out: &'a mut Vec<u8>,
) -> lr_cli::commands::confirm::Console<'a> {
    lr_cli::commands::confirm::Console {
        terminal,
        input,
        out,
    }
}

#[test]
fn the_offer_lists_the_old_copies_and_updates_them_after_a_yes() {
    let fake = Fake {
        calls: RefCell::new(vec![]),
        fail_on: None,
        missing: None,
        empty: None,
    };
    let (mut input, mut out) = (std::io::Cursor::new(b"yes\n".to_vec()), Vec::new());
    let lines = offer_updates(
        &fake,
        "0.12.0",
        false,
        false,
        &mut console(true, &mut input, &mut out),
    );
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines.iter().all(|l| l.starts_with("ok")), "{lines:?}");
    let shown = String::from_utf8(out).unwrap();
    assert!(shown.contains("0.5.0 -> 0.12.0"), "{shown}");
    assert!(shown.contains("update the plugins now? [y/N]"), "{shown}");
}

#[test]
fn without_a_yes_nothing_is_changed_and_the_lines_name_the_commands() {
    let fake = Fake {
        calls: RefCell::new(vec![]),
        fail_on: None,
        missing: None,
        empty: None,
    };
    let (mut input, mut out) = (std::io::Cursor::new(b"no\n".to_vec()), Vec::new());
    let lines = offer_updates(
        &fake,
        "0.12.0",
        false,
        false,
        &mut console(true, &mut input, &mut out),
    );
    assert!(lines.iter().all(|l| l.starts_with("warn")), "{lines:?}");
    assert!(
        lines[0].contains("claude plugin marketplace update al-localrunner"),
        "{lines:?}"
    );
    assert_eq!(
        fake.calls.borrow().len(),
        2,
        "only the two list commands ran: {:?}",
        fake.calls
    );
    let (mut input, mut out) = (std::io::Cursor::new(Vec::new()), Vec::new());
    let lines = offer_updates(
        &fake,
        "0.12.0",
        false,
        false,
        &mut console(false, &mut input, &mut out),
    );
    assert!(
        lines.iter().all(|l| l.starts_with("warn")),
        "no terminal: {lines:?}"
    );
}

#[test]
fn dry_run_lists_and_current_plugins_say_they_are_current() {
    let fake = Fake {
        calls: RefCell::new(vec![]),
        fail_on: None,
        missing: None,
        empty: None,
    };
    let (mut input, mut out) = (std::io::Cursor::new(Vec::new()), Vec::new());
    let lines = offer_updates(
        &fake,
        "0.12.0",
        false,
        true,
        &mut console(true, &mut input, &mut out),
    );
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(out.is_empty());
    let lines = offer_updates(
        &fake,
        "0.5.0",
        true,
        false,
        &mut console(true, &mut input, &mut out),
    );
    assert_eq!(
        lines,
        [
            "ok    plugins in claude: already current (0.12.0, 0.5.0)",
            "ok    plugins in codex: already current (0.5.0)"
        ]
    );
}

#[test]
fn a_failed_list_command_is_reported_and_not_skipped_silently() {
    let fake = Fake {
        fail_on: Some("codex plugin list"),
        ..fresh()
    };
    let lines = quiet(&fake, Some(&Selection::All), None);
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("warn  plugins in codex: failed: `codex plugin list`: exit 1")),
        "{lines:?}"
    );
}

#[test]
fn an_agent_without_work_still_gets_its_line() {
    let fake = Fake {
        missing: Some("codex"),
        ..fresh()
    };
    let (mut input, mut out) = (std::io::Cursor::new(Vec::new()), Vec::new());
    let lines = offer_updates(
        &fake,
        "0.5.0",
        true,
        false,
        &mut console(true, &mut input, &mut out),
    );
    assert!(
        lines.contains(&"ok    plugins in claude: already current (0.12.0, 0.5.0)".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"note  plugins in codex: skipped: codex is not in PATH".to_string()),
        "{lines:?}"
    );
    assert!(
        !fake.calls.borrow().iter().any(|c| c.starts_with("codex")),
        "{:?}",
        fake.calls
    );
}

#[test]
fn an_agent_without_the_plugin_says_so() {
    let fake = Fake {
        empty: Some("codex"),
        ..fresh()
    };
    let lines = quiet(&fake, Some(&Selection::All), None);
    assert!(
        lines.contains(
            &"note  plugins in codex: skipped: no localrunner plugin is installed".to_string()
        ),
        "{lines:?}"
    );
}

fn quiet(fake: &Fake, selection: Option<&Selection>, here: Option<&str>) -> Vec<String> {
    quiet_at(fake, "0.12.0", selection, here)
}

fn quiet_at(
    fake: &Fake,
    new: &str,
    selection: Option<&Selection>,
    here: Option<&str>,
) -> Vec<String> {
    let (mut input, mut out) = (std::io::Cursor::new(b"yes\n".to_vec()), Vec::new());
    let here = here.map(PathBuf::from);
    offered(
        fake,
        new,
        (false, false),
        selection,
        here.as_deref(),
        &mut console(true, &mut input, &mut out),
    )
}

fn fresh() -> Fake {
    Fake {
        calls: RefCell::new(vec![]),
        fail_on: None,
        missing: None,
        empty: None,
    }
}

#[test]
fn the_selection_reads_all_none_and_a_list_and_refuses_an_unknown_word() {
    assert_eq!(Selection::parse("all"), Ok(Selection::All));
    assert_eq!(Selection::parse("none"), Ok(Selection::None));
    assert_eq!(
        Selection::parse("user, Codex"),
        Ok(Selection::Words(vec!["user".into(), "codex".into()]))
    );
    assert!(Selection::parse("everything")
        .unwrap_err()
        .contains("everything"));
    assert!(Selection::parse("").is_err());
}

#[test]
fn without_a_selection_a_copy_of_another_project_is_left_alone_and_named_apart() {
    let fake = fresh();
    let lines = quiet(&fake, None, Some("D:\\work\\here"));
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("ok") && l.contains("in codex")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("note") && l.contains("another project, left alone")),
        "{lines:?}"
    );
    assert!(
        !fake
            .calls
            .borrow()
            .iter()
            .any(|c| c.contains("--scope project")),
        "{:?}",
        fake.calls
    );
}

#[test]
fn a_copy_of_the_current_project_is_updated_without_a_selection() {
    let fake = fresh();
    let lines = quiet(&fake, None, Some("D:\\work\\Al.Tabs"));
    assert!(lines.iter().all(|l| l.starts_with("ok")), "{lines:?}");
    assert!(fake
        .calls
        .borrow()
        .iter()
        .any(|c| c.contains("--scope project")));
}

#[test]
fn a_selection_is_the_answer_and_only_the_named_copies_change() {
    let fake = fresh();
    let lines = quiet(
        &fake,
        Some(&Selection::parse("codex").unwrap()),
        Some("D:\\work\\here"),
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("ok") && l.contains("in codex")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("not in --plugins")),
        "{lines:?}"
    );
    assert!(!fake
        .calls
        .borrow()
        .iter()
        .any(|c| c.contains("plugin update")));
}

#[test]
fn all_takes_other_projects() {
    let fake = fresh();
    let lines = quiet(&fake, Some(&Selection::All), Some("D:\\work\\here"));
    assert!(lines.iter().all(|l| l.starts_with("ok")), "{lines:?}");
    assert!(fake
        .calls
        .borrow()
        .iter()
        .any(|c| c.contains("--scope project")));
}

#[test]
fn plugins_none_runs_no_plugin_command_and_says_so() {
    for dry_run in [false, true] {
        let fake = fresh();
        let (mut input, mut out) = (std::io::Cursor::new(Vec::new()), Vec::new());
        let lines = offered(
            &fake,
            "0.13.0",
            (true, dry_run),
            Some(&Selection::None),
            None,
            &mut console(true, &mut input, &mut out),
        );
        assert_eq!(lines, ["note  plugins: skipped (--plugins none)"]);
        assert!(fake.calls.borrow().is_empty());
    }
}

#[test]
fn a_selection_updates_only_the_copies_it_names_after_the_handover() {
    for (word, expected) in [
        ("user", ["--scope user", "codex plugin add"].as_slice()),
        ("project", ["--scope project"].as_slice()),
    ] {
        let passed = Selection::parse(word).unwrap().to_string();
        let selection = Selection::parse(&passed).unwrap();
        let fake = fresh();
        quiet_at(&fake, "0.13.0", Some(&selection), None);
        let calls = fake.calls.borrow();
        let updates: Vec<&String> = calls
            .iter()
            .filter(|c| c.contains("plugin update") || c.contains("plugin add"))
            .collect();
        assert_eq!(updates.len(), expected.len(), "{word}: {updates:?}");
        assert!(
            expected.iter().zip(&updates).all(|(e, u)| u.contains(e)),
            "{word}: {updates:?}"
        );
    }
}

struct ClaudeAnswers(&'static str);

impl Agents for ClaudeAnswers {
    fn run(&self, step: &Step) -> Result<String, String> {
        Ok(match step.program.as_str() {
            "claude" => self.0.to_string(),
            _ => CODEX.to_string(),
        })
    }
}

fn claude_lines(answer: &'static str) -> Vec<String> {
    let (mut input, mut out) = (std::io::Cursor::new(Vec::new()), Vec::new());
    offer_updates(
        &ClaudeAnswers(answer),
        "0.5.0",
        true,
        false,
        &mut console(true, &mut input, &mut out),
    )
}

#[test]
fn a_claude_list_that_cannot_be_read_is_a_failure() {
    for answer in [
        "not json",
        "",
        r#"{"plugins":[]}"#,
        r#"[{"name":"x"}]"#,
        "[1]",
    ] {
        let lines = claude_lines(answer);
        assert!(
            lines
                .iter()
                .any(|l| l
                    .starts_with("warn  plugins in claude: failed: `claude plugin list --json`: ")),
            "{answer:?}: {lines:?}"
        );
    }
}

#[test]
fn an_empty_claude_list_means_no_plugin_is_installed() {
    let lines = claude_lines("[]");
    assert!(
        lines.contains(
            &"note  plugins in claude: skipped: no localrunner plugin is installed".to_string()
        ),
        "{lines:?}"
    );
}

#[test]
fn a_list_that_fails_is_a_warning_with_the_commands_to_update_by_hand() {
    for (agent, other, commands) in [
        (
            "codex",
            "claude",
            "codex plugin marketplace upgrade al-localrunner && codex plugin add localrunner@al-localrunner",
        ),
        (
            "claude",
            "codex",
            "claude plugin marketplace update al-localrunner && claude plugin update localrunner@al-localrunner --scope user --yes",
        ),
    ] {
        let fake = Fake {
            fail_on: Some(if agent == "codex" {
                "codex plugin list"
            } else {
                "claude plugin list"
            }),
            ..fresh()
        };
        let lines = quiet(&fake, None, None);
        let warning = lines
            .iter()
            .find(|l| l.starts_with(&format!("warn  plugins in {agent}: failed: ")))
            .unwrap_or_else(|| panic!("{lines:?}"));
        assert!(warning.contains(commands), "{warning}");
        assert!(warning.contains(&format!("--plugins {other}")), "{warning}");
        let (assumed, config) = match agent {
            "codex" => (
                "the usual marketplace al-localrunner is assumed",
                "~/.codex/config.toml",
            ),
            _ => (
                "the usual marketplace al-localrunner and user scope are assumed",
                "~/.claude/plugins/installed_plugins.json",
            ),
        };
        assert!(warning.contains(assumed), "{warning}");
        assert!(warning.contains(config), "{warning}");
    }
}

#[test]
fn an_agent_that_the_selection_excludes_is_not_asked() {
    for (words, excluded) in [
        ("claude", "codex"),
        ("codex", "claude"),
        ("project", "codex"),
    ] {
        let fake = fresh();
        let lines = quiet(&fake, Some(&Selection::parse(words).unwrap()), None);
        assert!(
            !fake.calls.borrow().iter().any(|c| c.starts_with(excluded)),
            "{words}: {:?}",
            fake.calls
        );
        assert!(
            lines.contains(&format!(
                "note  plugins in {excluded}: skipped (not in --plugins)"
            )),
            "{words}: {lines:?}"
        );
    }
    let fake = fresh();
    quiet(&fake, Some(&Selection::parse("user").unwrap()), None);
    for agent in ["claude", "codex"] {
        let list = format!("{agent} plugin list");
        assert!(fake.calls.borrow().iter().any(|c| c.starts_with(&list)));
    }
}

struct SilentCodex(PathBuf);

impl Agents for SilentCodex {
    fn run(&self, step: &Step) -> Result<String, String> {
        match step.program.as_str() {
            "claude" => Ok("[]".to_string()),
            _ => Err("no answer within 15 s".to_string()),
        }
    }

    fn codex_cache(&self) -> Option<Vec<String>> {
        codex_cache_versions(&self.0)
    }
}

/// The codex line of a silent list command over a codex home that holds `versions`, each as
/// `<marketplace>/<plugin>/<version>` under `plugins/cache`.
fn codex_line(versions: &[&str], dry_run: bool) -> String {
    let home = TempDir::new("codex-home");
    for v in versions {
        std::fs::create_dir_all(home.path().join("plugins/cache").join(v)).unwrap();
    }
    let (mut input, mut out) = (std::io::Cursor::new(Vec::new()), Vec::new());
    let lines = offered(
        &SilentCodex(home.path().to_path_buf()),
        "0.38.0",
        (true, dry_run),
        None,
        None,
        &mut console(true, &mut input, &mut out),
    );
    lines
        .into_iter()
        .find(|l| l.contains("plugins in codex"))
        .unwrap()
}

#[test]
fn a_silent_codex_list_with_a_current_cache_is_already_current() {
    for dry_run in [false, true] {
        assert_eq!(
            codex_line(&["al-localrunner/localrunner/0.38.0"], dry_run),
            "ok    plugins in codex: already current (0.38.0, read from the plugin cache)"
        );
    }
    assert_eq!(
        codex_line(
            &[
                "al-localrunner/localrunner/0.9.0",
                "al-localrunner/localrunner/0.38.0",
                "fork/localrunner/0.39.0",
                "docker/docker-skills/0.3.1",
            ],
            false
        ),
        "ok    plugins in codex: already current (0.38.0, 0.39.0, read from the plugin cache)"
    );
}

#[test]
fn a_silent_codex_list_with_an_old_or_unexpected_cache_is_the_warning() {
    for versions in [
        &["al-localrunner/localrunner/0.37.0"][..],
        &[
            "al-localrunner/localrunner/0.38.0",
            "fork/localrunner/0.37.0",
        ],
        &[],
        &["docker/docker-skills/0.38.0"],
        &["al-localrunner/localrunner"],
        &[
            "al-localrunner/localrunner/0.38.0",
            "al-localrunner/localrunner/latest",
        ],
    ] {
        let line = codex_line(versions, false);
        assert!(
            line.starts_with(
                "warn  plugins in codex: failed: `codex plugin list`: no answer within 15 s; "
            ),
            "{versions:?}: {line}"
        );
    }
}

/// A directory entry whose metadata cannot be read: a link to a directory that does not exist.
fn dangling_link(path: &std::path::Path) {
    let target = path.with_file_name("gone");
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, path).unwrap();
    #[cfg(windows)]
    {
        let native = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &native(path), &native(&target)])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
}

#[test]
fn a_cache_entry_that_cannot_be_read_hides_the_current_copies() {
    for parent in [
        "plugins/cache",
        "plugins/cache/al-localrunner/localrunner",
    ] {
        let home = TempDir::new("codex-home");
        std::fs::create_dir_all(
            home.path()
                .join("plugins/cache/al-localrunner/localrunner/0.38.0"),
        )
        .unwrap();
        assert!(codex_cache_versions(home.path()).is_some());
        dangling_link(&home.path().join(parent).join("broken"));
        assert_eq!(codex_cache_versions(home.path()), None, "{parent}");
    }
}
