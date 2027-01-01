use crate::common::fake_roles::{with_runner, FakeControl, FakeElevator};
use crate::common::TempDir;
use lr_cli::commands::secret_cmd::{
    list_from_report, list_with_problems, remove_with, set_with, valid_name, SetArgs, ValueSource,
};
use lr_cli::paths::Layout;
use std::io::Cursor;

const RUNNER: &str =
    "mem_mb = 1024\ncpu = 1\n\n[env]\npath = \"/bin\"\n\n[limits]\nmax_job_timeout_s = 3600\n";

fn layout(dir: &TempDir) -> Layout {
    let layout = with_runner(dir);
    std::fs::write(layout.runner_dir("r1").join("runner.toml"), RUNNER).unwrap();
    layout
}

fn args(name: &str, source: ValueSource) -> SetArgs {
    SetArgs {
        runner: "r1".into(),
        name: name.into(),
        source,
        dry_run: false,
        restart: false,
    }
}

async fn set(layout: &Layout, a: SetArgs, input: &str) -> (Result<i32, String>, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let roles = FakeControl::new(false, false);
    let elevator = FakeElevator::new(Ok(0));
    let mut stdin = Cursor::new(input.as_bytes().to_vec());
    let code = set_with(
        layout, a, false, &elevator, &roles, &mut stdin, &mut out, &mut err,
    )
    .await;
    (code, String::from_utf8(out).unwrap())
}

#[test]
fn a_secret_name_is_letters_digits_dash_and_underscore() {
    assert!(valid_name("CARGO_TOKEN"));
    assert!(valid_name("a-b_1"));
    assert!(!valid_name(""));
    assert!(!valid_name("a.b"));
    assert!(!valid_name("../x"));
    assert!(!valid_name("a b"));
}

#[tokio::test]
async fn set_stores_the_value_in_a_private_file_and_points_the_runner_at_it() {
    let dir = TempDir::new("secret-set");
    let layout = layout(&dir);
    let (code, out) = set(&layout, args("TOKEN", ValueSource::Stdin), "s3cret\n").await;
    assert_eq!(code, Ok(0), "{out}");
    let file = layout.root.join("secrets").join("r1").join("TOKEN");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "s3cret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let toml = std::fs::read_to_string(layout.runner_dir("r1").join("runner.toml")).unwrap();
    let parsed: toml::Value = toml::from_str(&toml).unwrap();
    assert_eq!(
        parsed["secret"]["TOKEN"]["from"].as_str().unwrap(),
        format!("file:{}", file.display()),
        "{toml}"
    );
    assert!(!out.contains("s3cret"), "the value is never printed: {out}");
}

#[tokio::test]
async fn dry_run_writes_neither_the_file_nor_the_config() {
    let dir = TempDir::new("secret-dry");
    let layout = layout(&dir);
    let mut a = args("TOKEN", ValueSource::Stdin);
    a.dry_run = true;
    let (code, out) = set(&layout, a, "s3cret").await;
    assert_eq!(code, Ok(0), "{out}");
    assert!(!layout.root.join("secrets").exists());
    let toml = std::fs::read_to_string(layout.runner_dir("r1").join("runner.toml")).unwrap();
    assert_eq!(toml, RUNNER);
    assert!(!out.contains("s3cret"), "{out}");
}

#[tokio::test]
async fn an_empty_value_and_a_bad_name_are_refused_before_anything_is_written() {
    let dir = TempDir::new("secret-bad");
    let layout = layout(&dir);
    let (code, _) = set(&layout, args("TOKEN", ValueSource::Stdin), "\n").await;
    assert!(code.unwrap_err().contains("empty"));
    let (code, _) = set(&layout, args("a/b", ValueSource::Stdin), "x").await;
    assert!(code.unwrap_err().contains("name"));
    assert!(!layout.root.join("secrets").exists());
}

#[tokio::test]
async fn remove_takes_the_entry_out_and_deletes_its_file() {
    let dir = TempDir::new("secret-remove");
    let layout = layout(&dir);
    set(&layout, args("TOKEN", ValueSource::Stdin), "s3cret")
        .await
        .0
        .unwrap();
    let file = layout.root.join("secrets").join("r1").join("TOKEN");
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = remove_with(
        &layout,
        "r1",
        "TOKEN",
        false,
        false,
        false,
        &FakeElevator::new(Ok(0)),
        &FakeControl::new(false, false),
        &mut out,
        &mut err,
    )
    .await;
    assert_eq!(code, Ok(0), "{}", String::from_utf8_lossy(&out));
    assert!(!file.exists());
    let toml = std::fs::read_to_string(layout.runner_dir("r1").join("runner.toml")).unwrap();
    assert!(!toml.contains("TOKEN"), "{toml}");
}

fn two_runners(dir: &TempDir) -> Layout {
    let layout = with_runner(dir);
    std::fs::create_dir_all(layout.runner_dir("r2")).unwrap();
    std::fs::write(layout.config_file("runner.toml"), RUNNER).unwrap();
    layout
}

async fn remove(layout: &Layout, runner: &str, name: &str) -> (Result<i32, String>, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = remove_with(
        layout,
        runner,
        name,
        false,
        false,
        false,
        &FakeElevator::new(Ok(0)),
        &FakeControl::new(false, false),
        &mut out,
        &mut err,
    )
    .await;
    (code, String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn a_secret_of_a_runner_without_an_own_copy_does_not_reach_its_sibling() {
    let dir = TempDir::new("secret-sibling");
    let layout = two_runners(&dir);
    let (code, out) = set(&layout, args("TOKEN", ValueSource::Stdin), "s3cret").await;
    assert_eq!(code, Ok(0), "{out}");
    let own = layout.runner_dir("r1").join("runner.toml");
    assert!(std::fs::read_to_string(own).unwrap().contains("TOKEN"));
    let template = layout.config_file("runner.toml");
    assert_eq!(std::fs::read_to_string(template).unwrap(), RUNNER);
    assert!(!layout.runner_dir("r2").join("runner.toml").exists());
}

#[tokio::test]
async fn a_secret_of_an_unknown_runner_is_refused_before_its_value_is_written() {
    let dir = TempDir::new("secret-unknown");
    let layout = two_runners(&dir);
    let mut a = args("TOKEN", ValueSource::Stdin);
    a.runner = "r11".into();
    let (code, _) = set(&layout, a, "s3cret").await;
    assert!(code.unwrap_err().contains("r11"));
    assert!(!layout.root.join("secrets").exists());
    let (code, _) = remove(&layout, "r11", "TOKEN").await;
    assert!(code.unwrap_err().contains("r11"));
}

fn secret_from(path: &std::path::Path) -> std::path::PathBuf {
    let table: toml::Value = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let from = table["secret"]["TOKEN"]["from"].as_str().unwrap();
    from.strip_prefix("file:").unwrap().into()
}

fn naming(value: &std::path::Path) -> String {
    let from = toml::Value::String(format!("file:{}", value.display()));
    format!("{RUNNER}\n[secret.TOKEN]\nfrom = {from}\n")
}

#[tokio::test]
async fn set_never_changes_a_value_that_the_template_or_another_runner_names() {
    for shared_by_template in [true, false] {
        let dir = TempDir::new("secret-shared-value");
        let layout = two_runners(&dir);
        let shared = layout.root.join("secrets").join("r1").join("TOKEN");
        std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
        std::fs::write(&shared, "old").unwrap();
        let reader = match shared_by_template {
            true => layout.config_file("runner.toml"),
            false => layout.runner_dir("r2").join("runner.toml"),
        };
        std::fs::write(&reader, naming(&shared)).unwrap();

        let (code, out) = set(&layout, args("TOKEN", ValueSource::Stdin), "new").await;
        assert_eq!(code, Ok(0), "{out}");
        assert_eq!(std::fs::read_to_string(&shared).unwrap(), "old");
        assert_eq!(secret_from(&reader), shared);
        let own = layout.runner_dir("r1").join("runner.toml");
        let value = secret_from(&own);
        assert_ne!(value, shared);
        assert_eq!(std::fs::read_to_string(&value).unwrap(), "new");

        let (code, out) = set(&layout, args("TOKEN", ValueSource::Stdin), "newer").await;
        assert_eq!(code, Ok(0), "{out}");
        assert_eq!(secret_from(&own), value, "its own file is used again");
        assert_eq!(std::fs::read_to_string(&value).unwrap(), "newer");

        let (code, out) = remove(&layout, "r1", "TOKEN").await;
        assert_eq!(code, Ok(0), "{out}");
        assert!(!value.exists(), "the value of r1 is deleted");
        assert_eq!(std::fs::read_to_string(&shared).unwrap(), "old");
    }
}

#[tokio::test]
async fn two_secrets_of_one_runner_that_name_one_value_file_do_not_change_each_other() {
    let dir = TempDir::new("secret-two-names");
    let layout = two_runners(&dir);
    let shared = layout.root.join("secrets").join("r1").join("TOKEN");
    std::fs::create_dir_all(shared.parent().unwrap()).unwrap();
    std::fs::write(&shared, "old").unwrap();
    let from = toml::Value::String(format!("file:{}", shared.display()));
    let both = format!("{}\n[secret.OTHER]\nfrom = {from}\n", naming(&shared));
    let own = layout.runner_dir("r1").join("runner.toml");
    std::fs::write(&own, &both).unwrap();

    let (code, out) = remove(&layout, "r1", "TOKEN").await;
    assert_eq!(code, Ok(0), "{out}");
    assert_eq!(std::fs::read_to_string(&shared).unwrap(), "old");
    assert!(out.contains("kept"), "{out}");

    std::fs::write(&own, &both).unwrap();
    let (code, out) = set(&layout, args("TOKEN", ValueSource::Stdin), "new").await;
    assert_eq!(code, Ok(0), "{out}");
    assert_eq!(
        std::fs::read_to_string(&shared).unwrap(),
        "old",
        "OTHER keeps its value"
    );
    let value = secret_from(&own);
    assert_ne!(value, shared);
    assert_eq!(std::fs::read_to_string(&value).unwrap(), "new");
}

#[tokio::test]
async fn a_config_that_cannot_be_checked_stops_set_and_remove_before_anything_changes() {
    for gone in [false, true] {
        let dir = TempDir::new("secret-unchecked");
        let layout = two_runners(&dir);
        let value = layout.root.join("secrets").join("r1").join("TOKEN");
        std::fs::create_dir_all(value.parent().unwrap()).unwrap();
        std::fs::write(&value, "old").unwrap();
        let own = layout.runner_dir("r1").join("runner.toml");
        std::fs::write(&own, naming(&value)).unwrap();
        let unreadable = match gone {
            true => {
                let started = dir.path().join("gone.toml");
                lr_cli::runner_file::record_start(&layout, "r2", Some(&started)).unwrap();
                started
            }
            false => {
                let broken = layout.runner_dir("r2").join("runner.toml");
                std::fs::write(&broken, format!("{}broken = [", naming(&value))).unwrap();
                broken
            }
        };

        let (code, _) = set(&layout, args("TOKEN", ValueSource::Stdin), "new").await;
        let e = code.unwrap_err();
        assert!(e.contains(&unreadable.display().to_string()), "{e}");
        let (code, _) = remove(&layout, "r1", "TOKEN").await;
        let e = code.unwrap_err();
        assert!(e.contains(&unreadable.display().to_string()), "{e}");

        assert_eq!(std::fs::read_to_string(&value).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&own).unwrap(), naming(&value));
    }
}

#[tokio::test]
async fn remove_deletes_no_file_that_the_entry_did_not_name() {
    let dir = TempDir::new("secret-foreign");
    let layout = two_runners(&dir);
    let own_dir = layout.root.join("secrets").join("r1");
    std::fs::create_dir_all(&own_dir).unwrap();
    let default = own_dir.join("TOKEN");
    let other = own_dir.join("OTHER");
    let outside = dir.path().join("token.txt");
    for file in [&default, &other, &outside] {
        std::fs::write(file, "keep").unwrap();
    }
    let own = layout.runner_dir("r1").join("runner.toml");
    let env = format!("{RUNNER}\n[secret.TOKEN]\nfrom = \"env:TOKEN\"\n");
    for text in [naming(&outside), naming(&other), env] {
        std::fs::write(&own, text).unwrap();
        let (code, out) = remove(&layout, "r1", "TOKEN").await;
        assert_eq!(code, Ok(0), "{out}");
        assert!(!std::fs::read_to_string(&own).unwrap().contains("TOKEN"));
        for file in [&default, &other, &outside] {
            assert!(file.exists(), "{} is kept: {out}", file.display());
        }
    }
}

#[tokio::test]
async fn remove_keeps_a_value_file_that_the_template_still_names() {
    let dir = TempDir::new("secret-template");
    let layout = two_runners(&dir);
    let value = layout.root.join("secrets").join("r1").join("TOKEN");
    std::fs::create_dir_all(value.parent().unwrap()).unwrap();
    std::fs::write(&value, "s3cret").unwrap();
    let from = toml::Value::String(format!("file:{}", value.display()));
    let text = format!("{RUNNER}\n[secret.TOKEN]\nfrom = {from}\n");
    let template = layout.config_file("runner.toml");
    std::fs::write(&template, &text).unwrap();

    let (code, out) = remove(&layout, "r1", "TOKEN").await;
    assert_eq!(code, Ok(0), "{out}");
    let own = std::fs::read_to_string(layout.runner_dir("r1").join("runner.toml")).unwrap();
    assert!(!own.contains("TOKEN"), "{own}");
    assert_eq!(std::fs::read_to_string(&template).unwrap(), text);
    assert!(value.exists(), "r2 reads the value through the template");
    assert!(
        out.contains("kept") && out.contains(&template.display().to_string()),
        "{out}"
    );
}

fn reporting_runner(name: &str, set: bool) -> lr_proto::RunnerInfo {
    use lr_proto::{RunnerInfo, WireCapabilities, WireSecret};
    RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        zone: None,
        name: name.into(),
        online: true,
        caps: WireCapabilities {
            core_score: None,
            bench: None,
            environment: None,
            os: None,
            secrets: std::collections::BTreeMap::from([(
                "TOKEN".to_string(),
                WireSecret {
                    source: "file".into(),
                    set,
                    checked_at: None,
                },
            )]),
            job_env: Default::default(),
            platforms: Default::default(),
            mem_mb: 1,
            cpu: 1,
            disk_mb: 1,
            programs: Default::default(),
            tags: Default::default(),
            max_job_timeout_s: None,
            services: Default::default(),
            machine: None,
            accept_min_mem_mb: None,
            accept_min_free_disk_mb: None,
            cache_max_mb: None,
            cache_used_mb: None,
            cache_free_mb: None,
            service_mem_mb: Default::default(),
            commands: Default::default(),
            enforcement: None,
            version: None,
            enforce_limit: false,
            programs_missing: Default::default(),
            program_versions: Default::default(),
        },
        last_seen: None,
        free_mem_mb: 0,
        free_cpu: 0,
        held_tags: Vec::new(),
        services: Vec::new(),
        unmet: Vec::new(),
        liveness: None,
        silent_for_s: None,
        kind: None,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
        reconnecting: false,
    }
}

fn broker(name: &str, runners: Vec<lr_proto::RunnerInfo>) -> (String, Vec<lr_proto::RunnerInfo>) {
    (name.to_string(), runners)
}

#[test]
fn secret_list_shows_the_secrets_a_remote_runner_reports() {
    let lines = list_from_report(
        vec![broker("vps", vec![reporting_runner("box", false)])],
        None,
        None,
    )
    .unwrap();
    assert_eq!(lines, vec!["box  TOKEN  file  not available".to_string()]);
    let lines = list_from_report(
        vec![broker("vps", vec![reporting_runner("local:box", true)])],
        Some("box"),
        None,
    )
    .unwrap();
    assert_eq!(lines, vec!["box  TOKEN  file  available".to_string()]);
}

#[test]
fn secret_list_broker_flag_keeps_only_runners_of_that_broker() {
    let per = || {
        vec![
            broker("office", vec![reporting_runner("a", true)]),
            broker("vps", vec![reporting_runner("b", true)]),
        ]
    };
    let lines = list_from_report(per(), None, Some("vps"))
        .unwrap()
        .join("\n");
    assert!(
        lines.contains("b  TOKEN") && !lines.contains("a  TOKEN"),
        "{lines}"
    );
    let lines = list_from_report(per(), None, None).unwrap().join("\n");
    assert!(
        lines.contains("a  TOKEN") && lines.contains("b  TOKEN"),
        "{lines}"
    );
}

#[test]
fn secret_list_prints_the_broker_when_names_clash() {
    let lines = list_from_report(
        vec![
            broker("office", vec![reporting_runner("r1", true)]),
            broker("vps", vec![reporting_runner("r1", false)]),
            broker("vps", vec![reporting_runner("solo", true)]),
        ],
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        lines,
        vec![
            "r1 (office)  TOKEN  file  available".to_string(),
            "r1 (vps)  TOKEN  file  not available".to_string(),
            "solo  TOKEN  file  available".to_string(),
        ]
    );
}

#[test]
fn secret_list_marks_an_unresponsive_runner() {
    let mut down = reporting_runner("box", true);
    down.online = false;
    let lines = list_from_report(vec![broker("vps", vec![down])], None, None).unwrap();
    assert_eq!(lines, vec!["box  not responding".to_string()]);
}

#[test]
fn secret_list_of_an_unknown_runner_is_an_error() {
    let err = list_from_report(
        vec![broker("vps", vec![reporting_runner("box", true)])],
        Some("nope"),
        None,
    )
    .unwrap_err();
    assert!(err.contains("nope"), "{err}");
}

fn unreachable_vps() -> String {
    "broker vps unreachable since 2026-12-04 10:00:00Z (the hub retries on its own)".to_string()
}

#[test]
fn an_unknown_runner_with_an_unreachable_broker_is_an_incomplete_search() {
    let err = list_with_problems(
        vec![broker("office", vec![reporting_runner("box", true)])],
        &[unreachable_vps()],
        Some("nope"),
        None,
    )
    .unwrap_err();
    assert!(
        err.contains("runner nope not found on the reachable brokers")
            && err.contains("broker vps unreachable since"),
        "{err}"
    );
    assert!(!err.contains("not known to any broker"), "{err}");
}

#[test]
fn an_unknown_runner_with_every_broker_answering_keeps_the_confirmed_text() {
    let err = list_with_problems(
        vec![broker("office", vec![reporting_runner("box", true)])],
        &[],
        Some("nope"),
        None,
    )
    .unwrap_err();
    assert_eq!(err, "runner nope is not known to any broker");
}

#[test]
fn a_found_runner_still_lists_the_broker_problems() {
    let lines = list_with_problems(
        vec![broker("office", vec![reporting_runner("box", true)])],
        &[unreachable_vps()],
        Some("box"),
        None,
    )
    .unwrap();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[1].contains("broker vps unreachable"), "{lines:?}");
}
