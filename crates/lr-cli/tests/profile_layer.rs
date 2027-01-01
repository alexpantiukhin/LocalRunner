use lr_cli::commands::args::{ProfileAction, RunnerAction};
use lr_cli::commands::profile_cmd::profiles_file;
use lr_cli::commands::{Cli, Command};
use lr_cli::layer_store::{
    files, findings, layer_of, orphans, project_values, set_aside, set_values, unset_values,
};
use lr_cli::needs_rows::needs_rows;
use lr_cli::profiles_view::{rows, text, Cell, Fits};
use lr_core::{parse_profile_file, ResourceLayer};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const PROFILES: &str = r#"
[profile.build]
zones = ["local"]
command = "cargo build"
timeout_s = 600
mem_mb = 8192
cpu = 4
tags = ["cargo"]

[profile.gate]
zones = ["local"]
steps = [
  { name = "a", command = "a", timeout_s = 10 },
  { name = "b", command = "b", timeout_s = 20 },
]
"#;

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("lr-layer-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Dir(dir)
    }

    fn put(&self, name: &str, text: &str) {
        std::fs::create_dir_all(&self.0).unwrap();
        std::fs::write(self.0.join(name), text).unwrap();
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mem(value: u64) -> ResourceLayer {
    ResourceLayer {
        mem_mb: Some(value),
        ..ResourceLayer::default()
    }
}

#[test]
fn set_creates_the_file_of_the_project_and_adds_to_it() {
    let dir = Dir::new();
    let path = set_values(&dir.0, "acme/app", "build", &mem(4096)).unwrap();
    assert_eq!(path.file_name().unwrap(), "acme-app.toml");
    let cpu = ResourceLayer {
        cpu: Some(2.into()),
        ..ResourceLayer::default()
    };
    assert_eq!(set_values(&dir.0, "acme/app", "build", &cpu).unwrap(), path);
    let (_, layer) = layer_of(&dir.0, "acme/app").unwrap().unwrap();
    assert_eq!(layer.profiles["build"].mem_mb, Some(4096));
    assert_eq!(layer.profiles["build"].cpu, Some(2.into()));
}

#[test]
fn another_project_with_the_same_file_name_gets_its_own_file() {
    let dir = Dir::new();
    set_values(&dir.0, "acme/app", "build", &mem(1)).unwrap();
    let other = set_values(&dir.0, "acme-app", "build", &mem(2)).unwrap();
    assert_eq!(other.file_name().unwrap(), "acme-app-2.toml");
}

#[test]
fn unset_returns_the_repository_value() {
    let dir = Dir::new();
    set_values(&dir.0, "acme/app", "build", &mem(4096)).unwrap();
    unset_values(&dir.0, "acme/app", "build", &["mem_mb".to_string()]).unwrap();
    let (_, layer) = layer_of(&dir.0, "acme/app").unwrap().unwrap();
    assert!(layer.profiles.is_empty(), "{layer:?}");
}

#[test]
fn set_keeps_the_comments_of_the_file() {
    let dir = Dir::new();
    dir.put(
        "mine.toml",
        "# my laptop\nproject = \"acme/app\"\n\n[profile.build]\nmem_mb = 1 # low\n",
    );
    let path = set_values(&dir.0, "acme/app", "build", &mem(2)).unwrap();
    assert_eq!(path, dir.0.join("mine.toml"));
    let text = std::fs::read_to_string(path).unwrap();
    assert!(
        text.contains("# my laptop") && text.contains("mem_mb = 2 # low"),
        "{text}"
    );
}

#[test]
fn set_refuses_a_conflicted_file_and_leaves_it() {
    let dir = Dir::new();
    let text = "project = \"acme/app\"\n<<<<<<< HEAD\n=======\n>>>>>>> b\n";
    dir.put("a.toml", text);
    let err = set_values(&dir.0, "acme/app", "build", &mem(2)).unwrap_err();
    assert!(
        err.contains("merge conflict") && err.contains("a.toml"),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(dir.0.join("a.toml")).unwrap(), text);
}

#[test]
fn rows_carry_the_repository_and_the_hub_values() {
    let file = parse_profile_file(PROFILES).unwrap();
    let dir = Dir::new();
    set_values(&dir.0, "acme/app", "build", &mem(4096)).unwrap();
    let (_, layer) = layer_of(&dir.0, "acme/app").unwrap().unwrap();
    let table = rows(&file, Some(&layer));
    assert_eq!(table[0].name, "build");
    assert_eq!(table[0].runs, "command");
    assert_eq!(
        table[0].mem_mb,
        Cell {
            value: Some(4096),
            repo: Some(8192),
            hub: true,
            formula: None,
        }
    );
    assert_eq!(
        table[0].cpu,
        Cell {
            value: Some(4),
            repo: Some(4),
            hub: false,
            formula: None,
        }
    );
    assert_eq!(table[1].runs, "2 steps");
    assert_eq!(table[1].timeout_s.value, Some(30));
    assert_eq!(table[1].mem_mb.value, None);
    let shown = text(&table);
    assert!(shown.contains("4096 hub (8192)"), "{shown}");
}

#[test]
fn an_entry_without_a_profile_is_an_orphan() {
    let dir = Dir::new();
    set_values(&dir.0, "acme/app", "gone", &mem(1)).unwrap();
    let (_, layer) = layer_of(&dir.0, "acme/app").unwrap().unwrap();
    assert_eq!(orphans(&layer, &["build".to_string()]), ["gone"]);
}

#[test]
fn set_and_unset_parse() {
    use clap::Parser;
    let parsed = Cli::try_parse_from([
        "localrunner",
        "profile",
        "set",
        "build",
        "--mem",
        "6g",
        "--timeout",
        "90",
    ])
    .unwrap();
    assert!(matches!(
        parsed.command,
        Command::Profile {
            action: ProfileAction::Set {
                mem: Some(6144),
                timeout: Some(_),
                ..
            }
        }
    ));
    assert!(Cli::try_parse_from(["localrunner", "profile", "unset", "build", "tags"]).is_err());
}

#[test]
fn the_job_rows_name_the_hub_values() {
    let file = parse_profile_file(PROFILES).unwrap();
    let mut requirements = lr_core::Requirements::from_profile(&file.profiles[0], None).unwrap();
    requirements.hub_values = vec!["mem_mb".into(), "cpu".into()];
    let rows = needs_rows(&lr_proto::JobNeeds {
        requirements,
        args: Default::default(),
        bound_args: Vec::new(),
        zones_default: true,
        ran_with: None,
    });
    assert!(rows
        .iter()
        .any(|r| r.label == "hub values" && r.value == "mem_mb, cpu"));
}

#[test]
fn findings_name_broken_duplicate_gone_and_orphaned_entries() {
    let dir = Dir::new();
    let gone = dir.0.join("gone").display().to_string();
    dir.put("a.toml", "nonsense");
    dir.put("b.toml", "project = \"o/r\"\n[profile.old]\nmem_mb = 1\n");
    dir.put("c.toml", "project = \"o/r\"\n");
    dir.put("d.toml", &format!("project = '{gone}'\n"));
    let known = ["build".to_string()];
    let lines = findings(&dir.0, Some(("o/r", &known))).join("\n");
    for part in [
        "a.toml",
        "more than one file",
        "does not exist",
        "profile old",
    ] {
        assert!(lines.contains(part), "{part}: {lines}");
    }
}

#[test]
fn the_profiles_file_is_the_one_of_the_named_project() {
    let dir = Dir::new();
    let folder = dir.0.join("other");
    std::fs::create_dir_all(folder.join(".localrunner")).unwrap();
    std::fs::write(folder.join(".localrunner").join("profiles.toml"), PROFILES).unwrap();
    let named = folder.display().to_string();
    assert!(profiles_file(None, Some(&named))
        .unwrap()
        .starts_with(&folder));
    let given = PathBuf::from("mine.toml");
    assert_eq!(profiles_file(Some(&given), Some(&named)).unwrap(), given);
    assert_eq!(
        profiles_file(None, None).unwrap(),
        PathBuf::from(".localrunner").join("profiles.toml")
    );
}

#[test]
fn the_table_shows_arguments_and_the_runners_that_fit() {
    let file = parse_profile_file(
        r#"
[profile.one]
zones = ["local"]
command = "t {pkg} {? {filter}}"
timeout_s = 60

[profile.one.args.pkg]

[profile.one.args.filter]

[profile.two]
zones = ["local"]
command = "true"
timeout_s = 60
"#,
    )
    .unwrap();
    let mut table = rows(&file, None);
    table[0].fits = Some(Fits {
        ok: Some(true),
        runners: vec!["home/box".into()],
        reason: None,
    });
    table[1].fits = Some(Fits {
        ok: Some(false),
        runners: Vec::new(),
        reason: Some("home/box: no tag x".into()),
    });
    let shown = text(&table);
    assert!(
        shown.contains("ARGS") && shown.contains("pkg*, filter"),
        "{shown}"
    );
    assert!(shown.contains("home/box"), "{shown}");
    assert!(shown.contains("two: home/box: no tag x"), "{shown}");
}

#[test]
fn removing_a_project_deletes_every_file_of_it_and_no_other() {
    let dir = Dir::new();
    assert_eq!(
        set_aside(&dir.0, "o/r").unwrap().delete(),
        Ok(Default::default()),
        "no folder yet"
    );
    dir.put(
        "a.toml",
        "project = \"o/r\"\n[profile.build]\nmem_mb = 4096\ncpu = 2\n",
    );
    dir.put("b.toml", "project = \"o/r\"\n");
    dir.put("c.toml", "project = \"o/other\"\n");
    let held = set_aside(&dir.0, "o/r").unwrap().delete().unwrap();
    assert_eq!(held.values, ["build (mem_mb 4096, cpu 2)"]);
    assert_eq!(held.files.len(), 2, "{held:?}");
    let left = files(&dir.0).unwrap();
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].0.ends_with("c.toml"), "{left:?}");
}

#[test]
fn a_file_that_cannot_be_deleted_is_an_error_and_gets_its_name_back() {
    let dir = Dir::new();
    dir.put("a.toml", "project = \"o/r\"\n");
    dir.put("b.toml", "project = \"o/r\"\n");
    let aside = set_aside(&dir.0, "o/r").unwrap();
    let stuck = dir.0.join("a.toml.forgotten");
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir(&stuck).unwrap();
    let e = aside.delete().unwrap_err();
    let (gone, kept) = e.split_once("still in force: ").expect(&e);
    assert!(gone.contains("deleted: ") && gone.contains("b.toml"), "{e}");
    assert!(kept.contains("a.toml") && !gone.contains("a.toml"), "{e}");
    assert!(!kept.contains("b.toml"), "{e}");
    assert!(dir.0.join("a.toml").is_dir(), "the name is given back");
    assert!(!stuck.exists());
    assert!(!dir.0.join("b.toml").exists());
    assert!(!dir.0.join("b.toml.forgotten").exists());
}

#[test]
fn a_file_that_cannot_be_deleted_does_not_replace_a_new_one_of_its_name() {
    let dir = Dir::new();
    dir.put("a.toml", "project = \"o/r\"\n");
    let aside = set_aside(&dir.0, "o/r").unwrap();
    let stuck = dir.0.join("a.toml.forgotten");
    std::fs::remove_file(&stuck).unwrap();
    std::fs::create_dir(&stuck).unwrap();
    dir.put("a.toml", "project = \"o/new\"\n");
    let e = aside.delete().unwrap_err();
    assert!(e.contains("a.toml.forgotten"), "{e}");
    assert!(!e.contains("in force: "), "{e}");
    assert!(stuck.is_dir());
    let kept = std::fs::read_to_string(dir.0.join("a.toml")).unwrap();
    assert_eq!(kept, "project = \"o/new\"\n");
}

#[test]
fn a_leftover_of_an_interrupted_removal_survives_the_next_one_and_is_reported() {
    let dir = Dir::new();
    let old = "project = \"o/r\"\n[profile.build]\nmem_mb = 1\n";
    for name in ["a.toml.forgotten", "a.toml.forgotten-2"] {
        dir.put(name, old);
    }
    dir.put("a.toml", "project = \"o/r\"\n");
    drop(set_aside(&dir.0, "o/r").unwrap());
    assert!(dir.0.join("a.toml").is_file(), "the name is given back");
    set_aside(&dir.0, "o/r").unwrap().delete().unwrap();
    assert!(!dir.0.join("a.toml").exists());
    for name in ["a.toml.forgotten", "a.toml.forgotten-2"] {
        assert_eq!(std::fs::read_to_string(dir.0.join(name)).unwrap(), old);
    }
    let lines = findings(&dir.0, None);
    assert_eq!(lines.len(), 2, "{lines:?}");
    for (line, name) in lines.iter().zip(["a.toml.forgotten", "a.toml.forgotten-2"]) {
        let file = dir.0.join(name).display().to_string();
        assert!(line.starts_with(&format!("{file}: ")), "{line}");
        let back = dir.0.join("a.toml").display().to_string();
        assert!(line.contains(&format!("rename it to {back}")), "{line}");
    }
}

#[test]
fn a_file_that_cannot_be_read_stops_the_removal() {
    let dir = Dir::new();
    dir.put("a.toml", "project = \"o/r\"\n");
    dir.put("b.toml", "nonsense");
    let e = set_aside(&dir.0, "o/r").err().expect("refused");
    assert!(e.contains("b.toml"), "{e}");
    assert!(project_values(&dir.0, "o/r").is_err());
    assert_eq!(files(&dir.0).unwrap().len(), 2);
}

#[test]
fn forget_needs_a_named_project() {
    use clap::Parser;
    assert!(Cli::try_parse_from(["localrunner", "profile", "forget", "--yes"]).is_err());
    let args = ["localrunner", "profile", "forget", "--project", "o/r"];
    assert!(matches!(
        Cli::try_parse_from(args).unwrap().command,
        Command::Profile {
            action: ProfileAction::Forget { yes: false, .. }
        }
    ));
}

fn cli(dir: &Dir, args: &[&str]) -> (i32, String) {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .arg("--state-dir")
        .arg(dir.0.join("state"))
        .arg("--config-dir")
        .arg(dir.0.join("config"))
        .args(args)
        .current_dir(&dir.0)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.code().unwrap_or(-1), text)
}

fn hub_layer(dir: &Dir) -> Option<String> {
    let profiles = dir.0.join("state").join("profiles");
    let found = files(&profiles).unwrap();
    found.into_iter().next().map(|(_, text)| text)
}

#[test]
fn set_writes_a_formula() {
    let dir = Dir::new();
    dir.put("keep", "");
    let (code, text) = cli(
        &dir,
        &[
            "profile",
            "set",
            "build",
            "--project",
            "acme/app",
            "--timeout",
            "200 + 400 / speed",
            "--cpu",
            "3",
        ],
    );
    assert_eq!(code, 0, "{text}");
    let written = hub_layer(&dir).expect("a layer file");
    assert!(
        written.contains("timeout_s = \"200 + 400 / speed\""),
        "{written}"
    );
    assert!(written.contains("cpu = 3"), "{written}");
}

#[test]
fn set_refuses_a_bad_formula_and_writes_nothing() {
    let dir = Dir::new();
    dir.put("keep", "");
    for (flag, key, value, why) in [
        (
            "--timeout",
            "timeout",
            "600 / sped",
            "unknown name `sped`: the only name is `speed`",
        ),
        ("--cpu", "cpu", "0", "it must be at least 1"),
    ] {
        let (code, text) = cli(
            &dir,
            &[
                "profile",
                "set",
                "build",
                "--project",
                "acme/app",
                flag,
                value,
            ],
        );
        assert_ne!(code, 0, "{text}");
        let wanted = format!(
            "--{key}: \"{value}\" is not a number or a formula ({why}); a formula has numbers, + - * /, parentheses and speed"
        );
        assert!(text.contains(&wanted), "{text}");
    }
    assert_eq!(hub_layer(&dir), None);
}

#[test]
fn a_formula_is_shown_with_its_value_at_speed_one() {
    let file = parse_profile_file(PROFILES).unwrap();
    let dir = Dir::new();
    let formula = ResourceLayer {
        timeout_s: Some(lr_core::Amount::Formula("200 + 400 / speed".into())),
        ..ResourceLayer::default()
    };
    set_values(&dir.0, "acme/app", "build", &formula).unwrap();
    let (_, layer) = layer_of(&dir.0, "acme/app").unwrap().unwrap();
    let table = rows(&file, Some(&layer));
    assert_eq!(table[0].timeout_s.value, Some(600));
    assert_eq!(
        table[0].timeout_s.formula.as_deref(),
        Some("200 + 400 / speed")
    );
    let shown = text(&table);
    assert!(
        shown.contains("200 + 400 / speed = 600 hub (600)"),
        "{shown}"
    );
}

#[test]
fn runner_speed_takes_a_value_a_clear_or_a_measurement() {
    use clap::Parser;
    let parse = |args: &[&str]| {
        Cli::try_parse_from([&["localrunner", "runner", "speed"], args].concat()).map(|c| c.command)
    };
    for (args, value, clear, measure) in [
        (&["home:r1", "0.5"][..], Some(0.5), false, false),
        (&["home:r1", "--clear"][..], None, true, false),
        (&["--measure"][..], None, false, true),
    ] {
        let Command::Runner {
            action:
                RunnerAction::Speed {
                    value: v,
                    clear: c,
                    measure: m,
                    ..
                },
        } = parse(args).unwrap()
        else {
            panic!("{args:?}")
        };
        assert_eq!((v, c, m), (value, clear, measure), "{args:?}");
    }
    for args in [
        &["home:r1"][..],
        &["home:r1", "2", "--clear"],
        &["home:r1", "--measure"],
        &["--clear"],
        &[],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}
