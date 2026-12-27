mod common;

use lr_broker::policy::HostResources;
use lr_cli::commands::join_cmd::with_flags;
use lr_cli::host::elevated_from;
use lr_cli::runner_config::{
    check_runner_name, elevation_allowed, instance_names, RunnerConfig, SecretFrom,
    DEFAULT_CHECK_TIMEOUT_S, MAX_COUNT,
};
use std::collections::BTreeSet;
use std::path::PathBuf;

const HOST: HostResources = HostResources {
    mem_mb: 32768,
    cpu: 12,
};

const ENV_PATH: &str = "[env]\npath = \"/usr/bin\"\n";

fn with_path(text: &str) -> String {
    let mut out = text.to_string();
    if !out.contains("[env]") {
        out = format!("{out}\n{ENV_PATH}");
    }
    if !out.contains("max_job_timeout_s") {
        if out.contains("[limits]") {
            out = out.replacen("[limits]\n", "[limits]\nmax_job_timeout_s = 3600\n", 1);
        } else {
            out = format!("{out}\n[limits]\nmax_job_timeout_s = 3600\n");
        }
    }
    out
}

fn parse(text: &str, name: Option<&str>) -> RunnerConfig {
    RunnerConfig::parse(
        &with_path(text),
        name,
        "host-pc",
        PathBuf::from("/state/r"),
        HOST,
    )
    .expect("parses")
}

#[test]
fn runner_without_declared_resources_takes_the_whole_host() {
    let c = parse("platforms = [\"linux\"]\n", None);
    assert_eq!((c.settings.mem_mb, c.settings.cpu), (32768, 12));
    assert_eq!(c.settings.name, "host-pc");
    assert!(c.settings.platforms.contains("linux"));
}

#[test]
fn declared_resources_are_what_the_runner_offers() {
    let c = parse("name = \"heavy\"\nmem_mb = 8192\ncpu = 4\n", None);
    assert_eq!((c.settings.mem_mb, c.settings.cpu), (8192, 4));
    assert_eq!(c.settings.name, "heavy");
    let partial = parse("cpu = 2\n", None);
    assert_eq!((partial.settings.mem_mb, partial.settings.cpu), (32768, 2));
}

#[test]
fn name_flag_beats_the_file_and_the_host() {
    assert_eq!(
        parse("name = \"file\"\n", Some("flag")).settings.name,
        "flag"
    );
    assert!(RunnerConfig::parse("", Some("bad:name"), "h", PathBuf::new(), HOST).is_err());
    assert!(RunnerConfig::parse("cpu = 0\n", None, "h", PathBuf::new(), HOST).is_err());
}

#[test]
fn count_makes_numbered_names() {
    assert_eq!(instance_names("box", 1).unwrap(), ["box"]);
    assert_eq!(
        instance_names("box", 3).unwrap(),
        ["box-1", "box-2", "box-3"]
    );
    assert!(instance_names("box", 0).is_err());
    assert_eq!(
        instance_names("box", MAX_COUNT).unwrap().len(),
        MAX_COUNT as usize
    );
    assert!(instance_names("box", MAX_COUNT + 1).is_err());
}

#[test]
fn elevation_and_secret_sources_are_read() {
    let c = parse(
        "allow_elevated = true\n[secret.registry_auth]\nfrom = \"env:REGISTRY_AUTH\"\n\
         [secret.signing]\nfrom = \"keychain:release\"\n",
        None,
    );
    assert!(c.allow_elevated);
    assert_eq!(
        c.secrets["registry_auth"],
        SecretFrom::Env("REGISTRY_AUTH".into())
    );
    assert_eq!(c.secrets["signing"], SecretFrom::Keychain("release".into()));
    assert!(!parse("", None).allow_elevated);
    let bad = with_path("[secret.x]\nfrom = \"vault:x\"\n");
    let e = RunnerConfig::parse(&bad, None, "h", PathBuf::new(), HOST).unwrap_err();
    assert!(e.to_string().contains("secret.x"), "{e}");
    assert!(e.to_string().contains("file:PATH"), "{e}");
}

#[test]
fn the_runner_tells_its_secrets_by_name_with_source_and_state_and_never_a_value() {
    let exe = toml::Value::String(format!(
        "file:{}",
        std::env::current_exe().unwrap().display()
    ));
    let gone = toml::Value::String(format!(
        "file:{}",
        std::env::temp_dir()
            .join("lr-no-such-secret-file")
            .display()
    ));
    let c = parse(
        &format!(
            "[secret.set_env]\nfrom = \"env:PATH\"\n[secret.unset_env]\nfrom = \"env:LR_NO_SUCH_VARIABLE_ZZ\"\n\
             [secret.there]\nfrom = {exe}\n[secret.gone]\nfrom = {gone}\n\
             [secret.vault]\nfrom = \"keychain:release\"\n\
             [job_env]\nJAVA_HOME = \"/opt/jdk\"\ninherit = [\"ANDROID_HOME\"]\n"
        ),
        None,
    );
    let wire = c.settings.capabilities(None);
    let state = |n: &str| (wire.secrets[n].source.as_str(), wire.secrets[n].set);
    assert_eq!(state("set_env"), ("env", true));
    assert_eq!(state("unset_env"), ("env", false));
    assert_eq!(state("there"), ("file", true));
    assert_eq!(state("gone"), ("file", false));
    assert_eq!(state("vault"), ("keychain", false));
    assert_eq!(
        wire.job_env.iter().map(String::as_str).collect::<Vec<_>>(),
        [
            "ANDROID_HOME",
            "JAVA_HOME",
            "PYTHONIOENCODING",
            "PYTHONUTF8"
        ]
    );
    let sent = serde_json::to_string(&wire).unwrap();
    assert!(!sent.contains("/opt/jdk"), "{sent}");
}

#[test]
fn a_file_secret_source_takes_an_absolute_path() {
    let path = std::env::temp_dir().join("fake-token");
    let from = toml::Value::String(format!("file:{}", path.display()));
    let c = parse(&format!("[secret.token]\nfrom = {from}\n"), None);
    assert_eq!(c.secrets["token"], SecretFrom::File(path));
    for relative in ["file:token", "file:", "file:./token"] {
        let bad = with_path(&format!("[secret.token]\nfrom = \"{relative}\"\n"));
        let e = RunnerConfig::parse(&bad, None, "h", PathBuf::new(), HOST).unwrap_err();
        assert!(e.to_string().contains("absolute path"), "{relative}: {e}");
    }
}

#[test]
fn programs_that_fail_their_lookup_or_check_are_not_offered() {
    let git_check = if cfg!(windows) { "exit 0" } else { "true" };
    let text = format!(
        "[programs]\ngit = {{ check = \"{git_check}\" }}\n\
         surely-missing-program-xyz = {{}}\n\
         failing = {{ path = \"{}\", check = \"exit 3\" }}\n{}",
        std::env::current_exe()
            .unwrap()
            .display()
            .to_string()
            .replace('\\', "\\\\"),
        common::env_path_toml()
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert!(c.settings.programs.contains("git"), "{problems:?}");
    assert!(!c.settings.programs.contains("surely-missing-program-xyz"));
    assert!(!c.settings.programs.contains("failing"));
    assert_eq!(problems.len(), 2, "{problems:?}");
    let reported = c.settings.capabilities(None);
    assert_eq!(
        reported.programs_missing.iter().collect::<Vec<_>>(),
        ["failing", "surely-missing-program-xyz"],
        "the runner tells the broker which programs it declared and did not find"
    );
    assert!(reported.programs.contains("git"));
    assert!(!reported.programs_missing.contains("git"));
}

#[test]
fn a_capability_with_a_check_and_no_path_is_decided_by_the_check_alone() {
    let (ok, fail) = if cfg!(windows) {
        ("exit 0", "exit 3")
    } else {
        ("true", "false")
    };
    let text = format!(
        "[programs]\nandroid-emulator = {{ check = \"{ok}\" }}\n\
         gradle = {{ check = \"{fail}\" }}\n\
         no-such-program-xyz = {{}}\n{}",
        common::env_path_toml()
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert!(
        c.settings.programs.contains("android-emulator"),
        "{problems:?}"
    );
    assert!(!c.settings.programs.contains("gradle"));
    assert!(!c.settings.programs.contains("no-such-program-xyz"));
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems
            .iter()
            .any(|p| p.starts_with("program gradle: check")),
        "{problems:?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p == "program no-such-program-xyz: not found in PATH"),
        "{problems:?}"
    );
    let reported = c.settings.capabilities(None);
    assert_eq!(
        reported.programs_missing.iter().collect::<Vec<_>>(),
        ["gradle", "no-such-program-xyz"]
    );
}

#[test]
fn a_check_that_outlives_its_timeout_is_stopped_and_the_program_is_not_offered() {
    assert_eq!(DEFAULT_CHECK_TIMEOUT_S, 10);
    let slow = if cfg!(windows) {
        r"%SystemRoot%\System32\PING.EXE -n 30 127.0.0.1"
    } else {
        "sleep 30"
    };
    let text = format!(
        "[programs]\nslow = {{ path = '{}', check = '{slow}', check_timeout_s = 1 }}\n{}",
        std::env::current_exe().unwrap().display(),
        common::env_path_toml()
    );
    let mut c = parse(&text, None);
    let started = std::time::Instant::now();
    let problems = c.check_programs();
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(
        problems,
        [format!("program slow: check `{slow}` took longer than 1s")]
    );
    assert!(c.settings.programs.is_empty());
}

#[test]
fn a_check_runs_with_the_variables_of_the_job_env_section() {
    let probe = if cfg!(windows) {
        r#"if "%CHK_VAR%"=="yes" (exit 0) else (exit 1)"#
    } else {
        r#"test "$CHK_VAR" = yes"#
    };
    let programs = format!(
        "[programs]\nprobe = {{ path = '{}', check = '{probe}' }}\n",
        std::env::current_exe().unwrap().display()
    );
    let mut with = parse(
        &format!(
            "{programs}{}[job_env]\nCHK_VAR = \"yes\"\n",
            common::env_path_toml()
        ),
        None,
    );
    let problems = with.check_programs();
    assert!(with.settings.programs.contains("probe"), "{problems:?}");
    let mut without = parse(&format!("{programs}{}", common::env_path_toml()), None);
    assert_eq!(without.check_programs().len(), 1);
    assert!(without.settings.programs.is_empty());
}

#[test]
fn a_valid_file_has_no_warnings() {
    let text = "name = \"a\"\nplatforms = [\"linux\"]\ntags = []\nmem_mb = 1024\ncpu = 2\n\
        allow_elevated = false\nallow_same_user_as_broker = false\n\
        [accept]\nmin_mem_mb = 1\n[limits]\nmax_job_timeout_s = 60\nenforce = \"warn\"\n\
        mem_headroom = 1.5\ndisk_headroom = 1.5\n\
        [cache]\nmax_size_gb = 1\nretention_days = 2\nevict = \"lru\"\n\
        [grace]\nbroker_lost_kill_s = 5\n\
        [env]\npath = \"/usr/bin\"\n[job_env]\nJAVA_HOME = \"/jdk\"\nHOME = \"/h\"\n\
        [[cleanup]]\nname = \"c\"\ncommand = \"x\"\ntimeout_s = 5\non = [\"failed\"]\n\
        [programs]\ngit = {}\n[secret.k]\nfrom = \"env:K\"\n\
        [commands]\nbuild = \"make\"\n\
        [service.db]\nstart = \"s\"\nready_check = \"r\"\nstop = \"x\"\nmax_lifetime_s = 9\n";
    assert_eq!(parse(text, None).warnings, Vec::<String>::new());
}

#[test]
fn unknown_keys_and_sections_are_warnings_not_errors() {
    let c = parse(
        "taggs = [\"x\"]\n[limit]\nmax_secs = 5\n[limits]\nmax_timeout = 5\n\
         [cache]\nmax_size = 1\n[secret.k]\nfrom = \"env:K\"\nextra = 1\n\
         [env]\npath = \"/usr/bin\"\nJAVA_HOME = \"/jdk\"\n",
        None,
    );
    assert_eq!(c.warnings.len(), 6, "{:?}", c.warnings);
    let all = c.warnings.join("\n");
    for needle in [
        "`taggs`",
        "`[limit]`",
        "`[limits]` max_timeout",
        "`[cache]` max_size",
        "`[secret.k]` extra",
        "`[env]` JAVA_HOME",
    ] {
        assert!(all.contains(needle), "{needle}: {all}");
    }
    assert!(all.contains("known"), "{all}");
}

#[test]
fn a_workspace_section_is_deprecated_not_unknown_and_not_an_error() {
    let c = parse("[workspace]\nroot = \"/work\"\n", None);
    assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
    let w = &c.warnings[0];
    assert!(
        w.contains("`[workspace]`") && w.contains("deprecated since 0.7.0, remove it"),
        "{w}"
    );
    assert!(!w.contains("unknown"), "{w}");
    let key = parse("workspace = \"x\"\n", None);
    assert!(
        key.warnings[0].contains("deprecated since 0.7.0, remove it"),
        "{:?}",
        key.warnings
    );
    let other = parse("[wrkspace]\nroot = 1\n", None);
    assert!(
        other.warnings[0].contains("unknown section"),
        "{:?}",
        other.warnings
    );
}

#[test]
fn a_check_does_not_see_what_jobs_do_not_get() {
    let probe = if cfg!(windows) {
        "if defined CARGO_MANIFEST_DIR (exit 0) else (exit 1)"
    } else {
        r#"test -n "$CARGO_MANIFEST_DIR""#
    };
    assert!(
        std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
        "the test process has the variable"
    );
    let text = format!(
        "[programs]\nprobe = {{ path = '{}', check = '{probe}' }}\n{}",
        std::env::current_exe().unwrap().display(),
        common::env_path_toml()
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert!(c.settings.programs.is_empty(), "{problems:?}");
    assert!(problems[0].contains("job environment"), "{problems:?}");
}

#[test]
fn names_that_leave_the_runner_directory_are_refused() {
    for bad in [".", "..", "...", "a/b", "a\\b", ""] {
        assert!(check_runner_name(bad).is_err(), "{bad:?} accepted");
    }
    assert!(check_runner_name("box-1").is_ok());
    assert!(RunnerConfig::parse("", Some(".."), "h", PathBuf::new(), HOST).is_err());
}

#[test]
fn names_windows_cannot_hold_as_a_directory_are_refused() {
    for bad in [
        "CON", "con", "NUL", "nul.txt", "Con.txt", "PRN", "AUX", "COM1", "com9", "LPT1",
        "lpt9.log", "COM¹", "CONIN$", "box.", "box ", "box..",
    ] {
        assert!(check_runner_name(bad).is_err(), "{bad:?} accepted");
    }
    for good in ["console", "com10", "nullable", "box.1", "a.b"] {
        assert!(check_runner_name(good).is_ok(), "{good:?} refused");
    }
}

#[test]
fn resources_above_the_host_or_an_unmeasured_host_are_refused() {
    let err = |text: &str, host: HostResources| {
        RunnerConfig::parse(text, None, "h", PathBuf::new(), host)
            .unwrap_err()
            .to_string()
    };
    assert!(err("mem_mb = 65536\n", HOST).contains("mem_mb"));
    assert!(err("cpu = 13\n", HOST).contains("cpu"));
    let unmeasured = HostResources { mem_mb: 0, cpu: 4 };
    assert!(err("", unmeasured).contains("mem_mb"));
    let text = with_path("mem_mb = 2048\n");
    let declared = RunnerConfig::parse(&text, None, "h", PathBuf::new(), unmeasured)
        .expect("a declared size needs no measurement");
    assert_eq!(declared.settings.mem_mb, 2048);
}

#[test]
fn elevated_start_needs_allow_elevated() {
    assert!(elevation_allowed(false, false).is_ok());
    assert!(elevation_allowed(true, true).is_ok());
    let refused = elevation_allowed(true, false).unwrap_err();
    assert!(refused.contains("allow_elevated"), "{refused}");
}

#[test]
fn runner_without_env_path_does_not_start() {
    let e = RunnerConfig::parse("[programs]\ngit = {}\n", None, "h", PathBuf::new(), HOST)
        .unwrap_err()
        .to_string();
    assert!(e.contains("[env] path") && e.contains("13.4"), "{e}");
    for blank in ["", "   "] {
        let text = format!("[env]\npath = \"{blank}\"\n");
        let e = RunnerConfig::parse(&text, None, "h", PathBuf::new(), HOST)
            .unwrap_err()
            .to_string();
        assert!(e.contains("[env] path") && e.contains("13.4"), "{e}");
    }
    let set = parse("[env]\npath = \"/opt/tools/bin\"\n", None);
    assert_eq!(set.settings.path.as_deref(), Some("/opt/tools/bin"));
}

#[test]
fn platforms_and_tags_flags_override_the_file() {
    let file =
        "name = \"box\"\nplatforms = [\"linux\"]\ntags = [\"gpu\"]\n\n[env]\npath = \"/opt/bin\"\n";
    let list = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let text = with_flags(file.into(), &list(&["windows", "android"]), &list(&["emu"])).unwrap();
    let c = parse(&text, None);
    let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    assert_eq!(c.settings.platforms, set(&["android", "windows"]));
    assert_eq!(c.settings.tags, set(&["emu"]));
    assert_eq!(c.settings.name, "box");
    assert_eq!(c.settings.path.as_deref(), Some("/opt/bin"));
    let only_tags = parse(
        &with_flags(file.into(), &[], &list(&["emu"])).unwrap(),
        None,
    );
    assert_eq!(
        only_tags.settings.platforms,
        set(&["linux"]),
        "no --platforms keeps the file's"
    );
    let untouched = parse(&with_flags(file.into(), &[], &[]).unwrap(), None);
    assert_eq!(
        (untouched.settings.platforms, untouched.settings.tags),
        (set(&["linux"]), set(&["gpu"]))
    );
}

#[test]
fn undetermined_rights_count_as_elevated() {
    assert!(
        elevated_from(None, Some("S-1-5-21-1-2-3-1001")),
        "token unreadable"
    );
    assert!(elevated_from(Some(false), None), "user unreadable");
    assert!(elevated_from(None, None));
    assert!(elevated_from(Some(false), Some("S-1-5-18")), "SYSTEM");
    assert!(elevated_from(Some(true), Some("S-1-5-21-1-2-3-1001")));
    assert!(!elevated_from(Some(false), Some("S-1-5-21-1-2-3-1001")));
    let refused = elevation_allowed(elevated_from(None, None), false).unwrap_err();
    assert!(refused.contains("allow_elevated"), "{refused}");
}

#[test]
fn programs_are_looked_up_in_env_path_not_in_the_process_path() {
    assert!(
        lr_cli::runner_config::find_in_path("git", &std::env::var("PATH").unwrap()).is_some(),
        "the test process finds git on its own PATH"
    );
    let dir = common::TempDir::new("env-path-only");
    let text = format!(
        "[programs]\ngit = {{}}\n\n[env]\npath = {}\n",
        toml::Value::String(dir.path().display().to_string())
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert!(
        !c.settings.programs.contains("git"),
        "git is not in [env] path, so jobs could not run it"
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("program git:"), "{problems:?}");
}

#[test]
fn allow_same_user_as_broker_is_false_by_default_and_must_be_a_boolean() {
    assert!(!parse("", None).allow_same_user_as_broker);
    assert!(parse("allow_same_user_as_broker = true\n", None).allow_same_user_as_broker);
    assert!(lr_cli::runner_config::allows_same_user_as_broker(
        "allow_same_user_as_broker = true\n"
    ));
    assert!(!lr_cli::runner_config::allows_same_user_as_broker(
        "allow_same_user_as_broker = \"yes\"\n"
    ));
    let typo = RunnerConfig::parse(
        &with_path("allow_same_user_as_broker = \"yes\"\n"),
        None,
        "host-pc",
        PathBuf::from("/state/r"),
        HOST,
    );
    assert!(typo.is_err(), "{typo:?}");
}

#[test]
fn limits_cleanup_and_job_env_survive_the_assembly_parse() {
    let cfg = parse(
        "[limits]\nenforce = \"warn\"\nmem_headroom = 1.5\n\n[job_env]\nFOO = \"1\"\n\n[[cleanup]]\nname = \"c\"\ncommand = \"x\"\ntimeout_s = 5\n",
        Some("r"),
    );
    let s = &cfg.settings;
    assert_eq!(s.enforce, Some(lr_abstractions::Enforce::Warn));
    assert_eq!(s.mem_headroom_pct, Some(150));
    assert_eq!(s.job_env["FOO"], "1");
    assert_eq!(
        (s.cleanup[0].name.as_str(), s.cleanup[0].timeout_s),
        ("c", 5)
    );
}

#[test]
fn the_limit_mode_survives_the_assembly_parse_and_a_typo_is_refused() {
    let cfg = parse("[limits]\nenforce = \"limit\"\n", Some("r"));
    assert_eq!(cfg.settings.enforce, Some(lr_abstractions::Enforce::Limit));
    let typo = RunnerConfig::parse(
        &with_path("[limits]\nenforce = \"limits\"\n"),
        Some("r"),
        "host-pc",
        PathBuf::from("/state/r"),
        HOST,
    );
    assert!(typo.is_err(), "{typo:?}");
}

#[test]
fn a_secret_name_cannot_be_inherited_from_the_process() {
    let text = "[job_env]\ninherit = [\"registry_auth\"]\n[secret.registry_auth]\nfrom = \"env:REGISTRY_AUTH\"\n";
    let err = RunnerConfig::parse(
        &with_path(text),
        Some("r"),
        "box",
        PathBuf::from("/s"),
        HOST,
    )
    .expect_err("refused")
    .to_string();
    assert!(
        err.contains("[secret.registry_auth]") && err.contains("never inherited"),
        "{err}"
    );
}

#[test]
fn doctor_notes_name_missing_inherited_variables_and_cargo_on_windows_without_msvc_variables() {
    let none = |_: &str| None::<String>;
    let cfg = parse(
        "[job_env]\ninherit = [\"USERPROFILE\", \"NOT_SET\"]\n[programs]\ncargo = {}\n",
        Some("r"),
    );
    let notes = cfg.env_notes(true, |n| (n == "USERPROFILE").then(|| "x".to_string()));
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert!(
        notes[0].contains("NOT_SET") && !notes[0].contains("USERPROFILE"),
        "{notes:?}"
    );
    assert!(
        notes[1].contains("ProgramFiles(x86)") && notes[1].contains("[job_env]"),
        "{notes:?}"
    );
    assert_eq!(
        cfg.env_notes(false, none).len(),
        1,
        "no cargo note outside Windows"
    );
    let ok = parse(
        "[job_env]\ninherit = [\"ProgramFiles(x86)\"]\n[programs]\ncargo = {}\n",
        Some("r"),
    );
    assert!(ok.env_notes(true, |_| Some("v".to_string())).is_empty());
    let plain = parse("", Some("r"));
    assert!(plain.env_notes(true, none).is_empty());
}

#[test]
fn a_runner_without_a_timeout_ceiling_is_refused_naming_the_key() {
    let e = RunnerConfig::parse(
        "name = \"box\"\n[env]\npath = \"/usr/bin\"\n",
        None,
        "host-pc",
        std::path::PathBuf::from("state"),
        HOST,
    )
    .expect_err("a runner states the longest job it takes")
    .to_string();
    assert!(e.contains("[limits] max_job_timeout_s"), "{e}");
    assert!(e.contains("3600"), "{e}");
}

#[test]
fn python_writes_utf8_unless_job_env_says_otherwise() {
    let defaults = parse("", None).settings.job_env;
    assert_eq!(defaults.get("PYTHONUTF8").map(String::as_str), Some("1"));
    assert_eq!(
        defaults.get("PYTHONIOENCODING").map(String::as_str),
        Some("utf-8")
    );
    let off = parse("[job_env]\nPYTHONUTF8 = \"0\"\n", None)
        .settings
        .job_env;
    assert_eq!(off.get("PYTHONUTF8").map(String::as_str), Some("0"));
    let lower = parse("[job_env]\npythonioencoding = \"cp1251\"\n", None)
        .settings
        .job_env;
    assert_eq!(
        lower.get("pythonioencoding").map(String::as_str),
        Some("cp1251")
    );
    assert!(!lower.contains_key("PYTHONIOENCODING"), "{lower:?}");
}

#[test]
fn min_free_gb_is_a_known_cache_key() {
    let table: toml::Table = toml::from_str("[cache]\nmin_free_gb = 5\n").unwrap();
    assert!(lr_cli::runner_keys::unknown_keys(&table).is_empty());
}

fn versioned(name: &str) -> (common::TempDir, String, String) {
    let dir = common::TempDir::new(name);
    let file = if cfg!(windows) { "tool.exe" } else { "tool" };
    let entry = |sub: &str| {
        let sub = dir.path().join(sub);
        std::fs::create_dir_all(&sub).unwrap();
        let path = sub.join(file);
        std::fs::write(&path, "").unwrap();
        toml::Value::String(path.display().to_string()).to_string()
    };
    let (old, new) = (entry("old"), entry("new"));
    (dir, old, new)
}

fn refused(text: &str) -> String {
    RunnerConfig::parse(&with_path(text), None, "h", PathBuf::new(), HOST)
        .unwrap_err()
        .to_string()
}

#[test]
fn several_versions_of_a_program_are_offered_in_their_order() {
    let (_dir, old, new) = versioned("versions-offered");
    let text = format!(
        "[programs]\nplain = {{ version = \"2.45.1\", check = \"exit 0\" }}\n\
         [[programs.tool]]\npath = {old}\nversion = \"0.5.0\"\n\
         [[programs.tool]]\npath = {new}\nversion = \"0.6.0\"\n{}",
        common::env_path_toml()
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert!(problems.is_empty(), "{problems:?}");
    let caps = c.settings.capabilities(None);
    assert_eq!(caps.program_versions["tool"], ["0.5.0", "0.6.0"]);
    assert_eq!(caps.program_versions["plain"], ["2.45.1"]);
    assert!(caps.programs.contains("tool"));
}

#[test]
fn a_version_that_fails_its_check_is_not_offered() {
    let (_dir, old, new) = versioned("versions-failed");
    let text = format!(
        "[[programs.tool]]\npath = {old}\nversion = \"0.5.0\"\ncheck = \"exit 3\"\n\
         [[programs.tool]]\npath = {new}\nversion = \"0.6.0\"\n{}",
        common::env_path_toml()
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with("program tool 0.5.0: "),
        "{problems:?}"
    );
    let caps = c.settings.capabilities(None);
    assert_eq!(caps.program_versions["tool"], ["0.6.0"]);
    assert!(caps.programs.contains("tool"));
    assert_eq!(
        caps.programs_missing.iter().collect::<Vec<_>>(),
        ["tool 0.5.0"]
    );
}

#[test]
fn wrong_program_entries_are_refused_by_name() {
    let (_dir, old, new) = versioned("versions-refused");
    let two = |a: &str, b: &str| format!("[[programs.tool]]\n{a}\n[[programs.tool]]\n{b}\n");
    let full = |path: &str, v: &str| format!("path = {path}\nversion = \"{v}\"");
    for bad in ["x", "1.2.3.4.5", "1.x", ""] {
        let e = refused(&format!("[programs]\ntool = {{ version = \"{bad}\" }}\n"));
        assert!(e.contains("tool") && e.contains("version"), "{bad}: {e}");
    }
    for name in ["a@1", "a>b", "a=b"] {
        let e = refused(&format!("[programs]\n\"{name}\" = {{}}\n"));
        assert!(e.contains(name), "{e}");
    }
    let e = refused(&two(&full(&old, "1"), "version = \"2\""));
    assert!(e.contains("tool") && e.contains("path"), "{e}");
    let e = refused(&two(&full(&old, "1"), &format!("path = {new}")));
    assert!(e.contains("tool") && e.contains("version"), "{e}");
    let e = refused(&two(&full(&old, "0.6"), &full(&new, "0.6.0")));
    assert!(e.contains("twice"), "{e}");
    let e = refused(&format!(
        "[programs]\nother = {{ {} }}\n",
        full(&old, "1").replace('\n', ", ")
    ));
    assert!(e.contains("other") && e.contains("tool"), "{e}");
    let e = refused("[programs]\ntool = { path = \"tool\", version = \"1\" }\n");
    assert!(e.contains("absolute"), "{e}");
    let e = refused("[programs]\ntool = { verison = \"1\" }\n");
    assert!(e.contains("verison"), "{e}");
    let e = refused("[[programs.tool]]\nverison = \"1\"\n");
    assert!(e.contains("verison"), "{e}");
    let e = refused("[programs]\ntool = \"1\"\n");
    assert!(e.contains("tool"), "{e}");
    assert!(refused("[programs]\ntool = []\n").contains("tool"));
}

#[test]
fn the_check_of_a_versioned_entry_finds_that_version_first() {
    let dir = common::TempDir::new("versions-check");
    let tool = |sub: &str, code: u8| {
        let sub = dir.path().join(sub);
        std::fs::create_dir_all(&sub).unwrap();
        let (file, text) = if cfg!(windows) {
            ("lrtool.cmd", format!("@exit /b {code}\r\n"))
        } else {
            ("lrtool", format!("#!/bin/sh\nexit {code}\n"))
        };
        let path = sub.join(file);
        std::fs::write(&path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    };
    let (old, new) = (tool("old", 3), tool("new", 0));
    let search = std::env::join_paths(
        std::iter::once(old.parent().unwrap().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let text = format!(
        "[programs]\nlrtool = {{ path = {}, version = \"2\", check = \"lrtool\" }}\n\
         [env]\npath = {}\n",
        toml::Value::String(new.display().to_string()),
        toml::Value::String(search.into_string().unwrap()),
    );
    let mut c = parse(&text, None);
    let problems = c.check_programs();
    assert!(problems.is_empty(), "{problems:?}");
}
