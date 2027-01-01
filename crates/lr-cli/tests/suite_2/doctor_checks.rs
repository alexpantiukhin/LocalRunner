use crate::common::TempDir;
use lr_cli::doctor::{checks_with, Check, Status};
use lr_cli::paths::Layout;
use lr_net::{BrokerIdentity, ClientKey, ListenAddr, Registry, TlsListener};
use lr_store::SqliteBrokerStore;
use std::process::Command;
use std::sync::Arc;

fn find<'a>(all: &'a [Check], name: &str) -> &'a Check {
    all.iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("no check {name}: {all:?}"))
}

fn runner_with_broker(layout: &Layout, name: &str, address: &str, fingerprint: &str) {
    let dir = layout.runner_dir(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("runner.toml"), "mem_mb = 1024\ncpu = 1\n").unwrap();
    std::fs::write(
        dir.join("broker.toml"),
        format!("address = {address:?}\nfingerprint = {fingerprint:?}\n"),
    )
    .unwrap();
    ClientKey::generate()
        .unwrap()
        .save(&dir.join("participant.key"))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_names_elevation_busy_ports_and_a_broker_with_another_certificate() {
    let dir = TempDir::new("doctor-checks");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    std::fs::create_dir_all(&layout.config).unwrap();

    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    std::fs::write(
        layout.config_file("policy.toml"),
        format!("[listen]\naddress = [\"127.0.0.1:{port}\"]\n"),
    )
    .unwrap();

    let elevated = checks_with(&layout, true).await;
    let rights = find(&elevated, "privileges");
    assert_eq!(rights.status, Status::Warn);
    assert!(rights.detail.contains("allow_elevated"), "{rights:?}");

    let identity = BrokerIdentity::generate().unwrap();
    let store = Arc::new(SqliteBrokerStore::open(&dir.path().join("broker.db")).unwrap());
    let registry = Arc::new(Registry::new(
        store,
        lr_cli::build::clock(),
        "m-broker",
        identity.fingerprint(),
    ));
    let listener = TlsListener::bind(
        ListenAddr::parse("127.0.0.1:0", false).unwrap(),
        &identity,
        registry,
    )
    .await
    .unwrap();
    let impostor = BrokerIdentity::generate()
        .unwrap()
        .fingerprint()
        .to_string();
    runner_with_broker(&layout, "r1", &listener.local_addr().to_string(), &impostor);
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let closed_addr = closed.local_addr().unwrap().to_string();
    drop(closed);
    runner_with_broker(
        &layout,
        "r2",
        &closed_addr,
        &identity.fingerprint().to_string(),
    );

    let ordinary = checks_with(&layout, false).await;
    assert_eq!(find(&ordinary, "privileges").status, Status::Ok);

    let port_check = find(&ordinary, &format!("port 127.0.0.1:{port}"));
    assert_eq!(port_check.status, Status::Warn, "{port_check:?}");

    let pinned = find(&ordinary, "runner r1 broker");
    assert_eq!(pinned.status, Status::Fail);
    assert!(pinned.detail.contains("wrong_fingerprint"), "{pinned:?}");
    let gone = find(&ordinary, "runner r2 broker");
    assert_eq!(gone.status, Status::Fail, "{gone:?}");
    std::fs::remove_dir_all(layout.runner_dir("r2")).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["doctor", "--json"])
        .env("LOCALRUNNER_STATE_DIR", &layout.root)
        .env("LOCALRUNNER_CONFIG_DIR", &layout.config)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "a failed check gives exit code 1"
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let statuses: Vec<&str> = json
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["status"].as_str().unwrap())
        .collect();
    assert!(
        statuses.contains(&"fail") && statuses.contains(&"warn"),
        "{json}"
    );
    drop(busy);
}

const OTHER_USER: &str = "[[local_user]]\nname = \"bob\"\n";
const RISK: &str = "runner r1 and broker user";

fn broker_and_runner(name: &str, policy: &str) -> (TempDir, Layout) {
    broker_and_runner_with(name, policy, "")
}

fn broker_and_runner_with(name: &str, policy: &str, runner_extra: &str) -> (TempDir, Layout) {
    let dir = TempDir::new(name);
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    std::fs::create_dir_all(&layout.config).unwrap();
    std::fs::write(layout.config_file("policy.toml"), policy).unwrap();
    let runner = layout.runner_dir("r1");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::write(
        runner.join("runner.toml"),
        format!(
            "{runner_extra}allow_elevated = true\nmem_mb = 1024\ncpu = 1\n{}",
            crate::common::env_path_toml()
        ),
    )
    .unwrap();
    (dir, layout)
}

const ALLOW: &str = "allow_same_user_as_broker = true\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_fails_a_runner_under_the_brokers_user_that_runs_any_command() {
    let (_dir, layout) = broker_and_runner("doctor-same-user", OTHER_USER);
    let all = checks_with(&layout, false).await;
    let risk = find(&all, RISK);
    assert_eq!(risk.status, Status::Fail, "{risk:?}");
    assert!(risk.detail.contains("spec 3.12"), "{risk:?}");
    assert!(
        risk.detail.contains("allow_same_user_as_broker = true"),
        "{risk:?}"
    );
    assert!(lr_cli::doctor::same_user_risk(&layout, true).is_some());
    assert_eq!(
        lr_cli::doctor::same_user_risk(&layout, false),
        None,
        "up without a runner in the plan says nothing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_only_warns_when_runner_toml_accepts_the_same_user_risk() {
    let (_dir, layout) = broker_and_runner_with("doctor-same-user-allowed", OTHER_USER, ALLOW);
    let all = checks_with(&layout, false).await;
    let risk = find(&all, RISK);
    assert_eq!(risk.status, Status::Warn, "{risk:?}");
    assert!(risk.detail.contains("spec 3.12"), "{risk:?}");
}

#[test]
fn the_verdict_refuses_without_the_setting_warns_with_it_and_ignores_a_lone_owner() {
    let (_dir, layout) = broker_and_runner("verdict-same-user", OTHER_USER);
    let refusal = lr_cli::doctor::same_user_verdict(&layout, false).unwrap_err();
    assert!(
        refusal.contains("refuses") && refusal.contains("allow_same_user_as_broker"),
        "{refusal}"
    );
    let warning = lr_cli::doctor::same_user_verdict(&layout, true).unwrap();
    assert!(warning.is_some_and(|w| w.contains("spec 3.12")));
    assert!(!lr_cli::doctor::runner_allows_same_user(&layout, "r1"));

    let user = lr_net::current_os_user().unwrap();
    let owner_only = format!("[[local_user]]\nname = {user:?}\n");
    let (_dir, single) = broker_and_runner("verdict-owner-only", &owner_only);
    assert_eq!(
        lr_cli::doctor::same_user_verdict(&single, false),
        Ok(None),
        "the [[local_user]] of the owner, as init writes it, admits nobody else"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn named_commands_for_every_client_need_no_warning() {
    let policy = format!("{OTHER_USER}\n[commands]\ndefault = \"named\"\n");
    let (_dir, layout) = broker_and_runner("doctor-named", &policy);
    let all = checks_with(&layout, false).await;
    assert!(all.iter().all(|c| c.name != RISK), "{all:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broker_only_its_owner_can_reach_needs_no_warning_and_no_policy_means_the_default() {
    let (_dir, layout) = broker_and_runner("doctor-owner-only", "");
    assert_eq!(lr_cli::doctor::same_user_risk(&layout, true), None);
    let all = checks_with(&layout, false).await;
    assert!(all.iter().all(|c| c.name != RISK), "{all:?}");
    std::fs::write(
        layout.config_file("policy.toml"),
        "[listen]\naddress = \"127.0.0.1:0\"\n",
    )
    .unwrap();
    assert!(lr_cli::doctor::same_user_risk(&layout, true).is_some());
    std::fs::remove_file(layout.config_file("policy.toml")).unwrap();
    assert_eq!(
        lr_cli::doctor::same_user_risk(&layout, true),
        None,
        "the default policy listens nowhere and names no other user"
    );
}

async fn up_runner(layout: &Layout) -> (i32, Vec<String>) {
    let started = std::sync::Mutex::new(Vec::new());
    let spawn = |argv: &[String]| -> std::io::Result<u32> {
        started.lock().unwrap().push(argv[..2].join(" "));
        Err(std::io::Error::other("not started in the test"))
    };
    let code = lr_cli::commands::up_cmd::up_with(
        layout,
        Some(lr_cli::commands::RoleArg::Runner),
        std::time::Duration::from_secs(1),
        &spawn,
    )
    .await
    .unwrap();
    (code, started.into_inner().unwrap())
}

#[tokio::test(start_paused = true)]
async fn up_refuses_a_runner_under_the_brokers_user_unless_runner_toml_accepts_it() {
    let (_dir, refused) = broker_and_runner("up-same-user", OTHER_USER);
    let (code, started) = up_runner(&refused).await;
    assert_eq!(code, 1);
    assert!(started.is_empty(), "{started:?}");

    let (_dir, allowed) = broker_and_runner_with("up-same-user-allowed", OTHER_USER, ALLOW);
    let (_, started) = up_runner(&allowed).await;
    assert_eq!(started, vec!["runner run"]);

    let user = lr_net::current_os_user().unwrap();
    let owner_only = format!("[[local_user]]\nname = {user:?}\n");
    let (_dir, single) = broker_and_runner("up-owner-only", &owner_only);
    let (_, started) = up_runner(&single).await;
    assert_eq!(
        started,
        vec!["runner run"],
        "the single local setup is untouched"
    );
}

fn runner_run(layout: &Layout) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_localrunner"))
        .args(["runner", "run", "--name", "r1"])
        .env("LOCALRUNNER_STATE_DIR", &layout.root)
        .env("LOCALRUNNER_CONFIG_DIR", &layout.config)
        .output()
        .unwrap()
}

#[test]
fn runner_run_refuses_to_start_under_the_brokers_user_without_the_setting() {
    let (_dir, layout) = broker_and_runner("run-same-user", OTHER_USER);
    let out = runner_run(&layout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("refuses to start") && stderr.contains("allow_same_user_as_broker"),
        "{stderr}"
    );
}

#[test]
fn doctor_reports_a_broker_database_that_no_service_state_uses() {
    use lr_cli::doctor::stale_broker_db;
    let dir = TempDir::new("doctor-stale-db");
    assert!(
        stale_broker_db(dir.path(), true, false).is_none(),
        "no file"
    );
    std::fs::write(dir.path().join("broker.db"), b"").unwrap();
    let found = stale_broker_db(dir.path(), true, false).expect("left over");
    assert_eq!(found.status, Status::Warn);
    assert!(found.detail.contains("left over"), "{}", found.detail);
    assert!(
        stale_broker_db(dir.path(), false, false).is_none(),
        "a broker started by hand owns the file"
    );
    assert!(
        stale_broker_db(dir.path(), true, true).is_none(),
        "the service's own state"
    );
}

const LOGIN_ONLY: &str =
    "starts at login only: it stops at logout and does not start after a reboot until someone logs in";

#[test]
fn doctor_warns_that_a_login_autostart_stops_at_logout() {
    use lr_cli::doctor::{autostart_check, parse_linger, AutostartFound};
    for linger in [None, Some(false)] {
        let found = AutostartFound {
            service: None,
            login: true,
            unit: None,
            linger,
            local_channel: false,
        };
        let c = autostart_check("box", &found).unwrap();
        assert_eq!(c.name, "runner box autostart");
        assert_eq!(c.status, Status::Warn, "{c:?}");
        assert!(c.detail.starts_with(LOGIN_ONLY), "{c:?}");
        assert!(
            c.detail.contains("autostart on runner box --service"),
            "{c:?}"
        );
    }
    assert_eq!(parse_linger("Linger=no\n"), Some(false));
    let nothing = AutostartFound {
        service: None,
        login: false,
        unit: None,
        linger: Some(true),
        local_channel: false,
    };
    assert_eq!(
        autostart_check("box", &nothing),
        None,
        "no autostart, nothing to say"
    );
}

#[test]
fn doctor_sends_a_local_channel_runner_to_join_before_a_service() {
    use lr_cli::doctor::{autostart_check, AutostartFound};
    let local = AutostartFound {
        service: None,
        login: true,
        unit: None,
        linger: None,
        local_channel: true,
    };
    let c = autostart_check("box", &local).unwrap();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.starts_with(LOGIN_ONLY), "{c:?}");
    for part in [
        "broker add --runners 1",
        "runner join <address> --name box",
        "autostart on runner box --service",
    ] {
        assert!(c.detail.contains(part), "{part}: {c:?}");
    }
    assert!(
        c.detail.contains("would be refused"),
        "the plain service advice is not given: {c:?}"
    );
}

#[test]
fn doctor_says_ok_for_a_service_or_a_lingering_user_unit() {
    use lr_cli::doctor::{autostart_check, parse_linger, AutostartFound};
    assert_eq!(parse_linger("Linger=yes\n"), Some(true));
    assert_eq!(parse_linger(""), None);
    assert_eq!(parse_linger("Failed to get user: No such user\n"), None);
    let lingering = AutostartFound {
        service: None,
        login: true,
        unit: None,
        linger: parse_linger("Linger=yes\n"),
        local_channel: false,
    };
    let c = autostart_check("box", &lingering).unwrap();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(c.detail.contains("linger"), "{c:?}");
    for running in [Some(true), None] {
        let service = AutostartFound {
            service: Some(running),
            login: false,
            unit: None,
            linger: None,
            local_channel: false,
        };
        let c = autostart_check("box", &service).unwrap();
        assert_eq!(c.status, Status::Ok, "{c:?}");
        assert!(c.detail.contains("OS service"), "{c:?}");
    }
    let stopped = AutostartFound {
        service: Some(Some(false)),
        login: false,
        unit: None,
        linger: None,
        local_channel: false,
    };
    let c = autostart_check("box", &stopped).unwrap();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("not running"), "{c:?}");
    let both = AutostartFound {
        service: Some(Some(true)),
        login: true,
        unit: None,
        linger: None,
        local_channel: false,
    };
    let c = autostart_check("box", &both).unwrap();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail.contains("autostart off runner box"),
        "a service and a login entry start the runner twice: {c:?}"
    );
}

#[test]
fn doctor_says_whether_a_linux_service_unit_delegates_its_cgroup() {
    use lr_cli::doctor::delegation_check;
    let unit = "[Service]\nUser=alex\nNoNewPrivileges=true\nDelegate=yes\n\n[Install]\n";
    let layout = lr_cli::paths::Layout::new("/srv/state".into(), "/srv/config".into());
    let exe = std::path::Path::new("/opt/lr/localrunner");
    let c = delegation_check("box", unit, exe, &layout);
    assert_eq!(c.name, "runner box memory limit");
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert!(c.detail.contains("Delegate=yes"), "{c:?}");
    let old = unit.replace("Delegate=yes\n", "");
    let c = delegation_check("box", &old, exe, &layout);
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("runs as `warn`"), "{c:?}");
    for verb in ["off", "on"] {
        let line = format!(
            "sudo '/opt/lr/localrunner' '--state-dir' '/srv/state' '--config-dir' '/srv/config' \
             'autostart' '{verb}' 'runner' 'box' '--service'"
        );
        assert!(
            c.detail.contains(&line),
            "an installed unit is rewritten by a reinstall with commands that run: {c:?}"
        );
    }
}

#[test]
fn runners_on_another_version_are_named_per_broker() {
    use lr_cli::doctor::{runner_version_checks, Status};
    use lr_core::Timestamp;
    use lr_proto::{RunnerInfo, WireCapabilities};
    let runner = |name: &str, version: Option<&str>| RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
        zone: None,
        name: name.into(),
        online: true,
        caps: WireCapabilities {
            bench: None,
            environment: None,
            os: None,
            secrets: Default::default(),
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
            version: version.map(str::to_string),
            enforce_limit: false,
            programs_missing: Default::default(),
            program_versions: Default::default(),
        },
        last_seen: Some(Timestamp(1)),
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
    };
    let per = vec![
        ("a".to_string(), vec![runner("r1", Some("1.2.0"))]),
        (
            "b".to_string(),
            vec![runner("r2", Some("1.1.0")), runner("r3", None)],
        ),
    ];
    let found = runner_version_checks(&per, "1.2.0");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].status, Status::Warn);
    assert!(
        found[0].detail.contains("r2 (1.1.0), r3 (unknown)"),
        "{}",
        found[0].detail
    );
    assert!(runner_version_checks(&per[..1], "1.2.0").is_empty());
}

#[test]
fn doctor_warns_about_runners_of_a_broker_that_miss_programs_but_not_about_its_own() {
    use lr_cli::doctor::{runner_program_checks, Status};
    use lr_core::Timestamp;
    use lr_proto::{RunnerInfo, WireCapabilities};
    let runner = |name: &str, missing: &[&str]| RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
        zone: None,
        name: name.into(),
        online: true,
        caps: WireCapabilities {
            bench: None,
            environment: None,
            os: None,
            secrets: Default::default(),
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
            programs_missing: missing.iter().map(|m| m.to_string()).collect(),
            program_versions: Default::default(),
        },
        last_seen: Some(Timestamp(1)),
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
    };
    let per = vec![(
        "office".to_string(),
        vec![
            runner("far", &["cargo", "npm"]),
            runner("ok", &[]),
            runner("local:mine", &["git"]),
        ],
    )];
    let checks = runner_program_checks(&per, &["mine".to_string()]);
    assert_eq!(checks.len(), 1, "{checks:?}");
    assert_eq!(checks[0].name, "broker office runner far");
    assert_eq!(checks[0].status, Status::Warn);
    assert_eq!(checks[0].detail, "programs not found: cargo, npm");
}

#[test]
fn the_files_of_an_old_user_broker_are_listed_for_removal() {
    use lr_cli::doctor::stale_broker_files;
    let dir = TempDir::new("stale-files");
    assert!(stale_broker_files(dir.path()).is_empty());
    for name in [
        "broker.db",
        "broker.db-wal",
        "broker.db-shm",
        "broker-cert.pem",
        "broker-key.pem",
        "hub.db",
    ] {
        std::fs::write(dir.path().join(name), "x").unwrap();
    }
    let names: Vec<String> = stale_broker_files(dir.path())
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "broker.db",
            "broker.db-wal",
            "broker.db-shm",
            "broker-cert.pem",
            "broker-key.pem"
        ]
    );
}

#[test]
fn a_second_broker_of_the_user_is_refused_while_the_service_is_installed() {
    use lr_cli::commands::roles_cmd::second_broker_refusal;
    assert!(second_broker_refusal(false, false).is_none());
    assert!(second_broker_refusal(true, true).is_none());
    assert!(second_broker_refusal(false, true)
        .unwrap()
        .contains("--state-dir"));
}

#[test]
fn doctor_warns_about_a_secret_whose_source_gives_nothing_without_its_value() {
    use lr_cli::doctor::{secret_checks, Status};
    use lr_cli::runner_config::SecretFrom;
    let mut sources = std::collections::BTreeMap::new();
    sources.insert(
        "TOKEN".to_string(),
        SecretFrom::Env("LR_SURELY_UNSET_VARIABLE".into()),
    );
    sources.insert(
        "FILE".to_string(),
        SecretFrom::File(std::path::PathBuf::from("/definitely/not/here")),
    );
    let found = secret_checks("r1", &sources);
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(found.iter().all(|c| c.status == Status::Warn));
    let text: String = found
        .iter()
        .map(|c| c.detail.clone())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("secret TOKEN: the variable LR_SURELY_UNSET_VARIABLE is not set"),
        "{text}"
    );
    assert!(
        text.contains("secret FILE: the file /definitely/not/here does not exist"),
        "{text}"
    );
    assert!(text.contains("localrunner secret set r1 TOKEN"), "{text}");
    assert!(secret_checks("r1", &Default::default()).is_empty());
}

#[test]
fn a_refused_connection_says_nothing_listens_and_how_a_service_is_started() {
    use lr_cli::doctor::dial_failure_text;
    for raw in [
        "Connection refused (os error 111)",
        "No connection could be made (os error 10061)",
    ] {
        let text = dial_failure_text("vps.example:7443", raw);
        assert!(
            text.starts_with("vps.example:7443: nothing listens there"),
            "{text}"
        );
        assert!(
            text.contains("systemctl start al-localrunner-broker"),
            "{text}"
        );
        assert!(text.contains("Start-Service AlLocalRunnerBroker"), "{text}");
        assert!(!text.contains("os error"), "{text}");
    }
    assert_eq!(
        dial_failure_text("h:1", "certificate mismatch"),
        "h:1: certificate mismatch"
    );
}

#[test]
fn a_secret_the_runner_unit_sets_is_not_reported_even_when_this_shell_lacks_it() {
    use lr_cli::doctor::secret_checks_in;
    use lr_cli::runner_config::SecretFrom;
    let mut sources = std::collections::BTreeMap::new();
    sources.insert(
        "TOKEN".to_string(),
        SecretFrom::Env("LR_SURELY_UNSET_VARIABLE".into()),
    );
    sources.insert(
        "OTHER".to_string(),
        SecretFrom::Env("LR_SURELY_UNSET_OTHER".into()),
    );
    let mut unit = std::collections::BTreeMap::new();
    unit.insert("LR_SURELY_UNSET_VARIABLE".to_string(), "value".to_string());
    unit.insert("LR_SURELY_UNSET_OTHER".to_string(), String::new());
    let found = secret_checks_in("r1", &sources, Some(&unit));
    assert_eq!(found.len(), 1, "{found:?}");
    let text = &found[0].detail;
    assert!(text.contains("secret OTHER"), "{text}");
    assert!(text.contains("not set by the unit of the runner"), "{text}");
    assert!(!text.contains("runner process"), "{text}");
    assert!(!text.contains("value"), "{text}");
}

#[test]
fn without_a_unit_the_text_names_this_shell_not_the_runner_process() {
    use lr_cli::doctor::secret_checks;
    use lr_cli::runner_config::SecretFrom;
    let mut sources = std::collections::BTreeMap::new();
    sources.insert(
        "TOKEN".to_string(),
        SecretFrom::Env("LR_SURELY_UNSET_VARIABLE".into()),
    );
    let text = secret_checks("r1", &sources)[0].detail.clone();
    assert!(text.contains("not set in this shell"), "{text}");
    assert!(!text.contains("runner process"), "{text}");
}

#[test]
fn the_disk_warning_comes_before_the_runner_stops_taking_orders() {
    use lr_cli::doctor::disk_note;
    assert!(disk_note(50_000, Some(10_000), None).is_none());
    let mut own = lr_runner::RunnerSettings::new("r", "/s".into());
    own.accept_min_free_disk_mb = Some(10_000);
    assert!(disk_note(15_000, Some(10_000), Some(&own))
        .unwrap()
        .contains("close to min_free_disk_mb 10000"));
    let stopped = disk_note(0, Some(10_000), Some(&own)).unwrap();
    assert!(stopped.contains("takes no orders"), "{stopped}");
    assert!(stopped.contains("runner cache clean"), "{stopped}");
    assert!(disk_note(1_000, None, None)
        .unwrap()
        .contains("no [accept] min_free_disk_mb"));
    assert!(disk_note(100_000, None, None).is_none());
}

#[test]
fn the_disk_warning_names_the_setting_that_sets_the_floor() {
    use lr_cli::doctor::disk_note;
    let mut own = lr_runner::RunnerSettings::new("r", "/s".into());
    own.accept_min_free_disk_mb = Some(1000);
    own.cache_min_free_gb = Some(20);
    let text = disk_note(0, Some(20_480), Some(&own)).unwrap();
    assert!(
        text.contains("below [cache] min_free_gb (20480 MB)"),
        "{text}"
    );
    assert!(!text.contains("min_free_disk_mb"), "{text}");
    let unknown = disk_note(0, Some(20_480), None).unwrap();
    assert!(
        unknown.contains("min_free_disk_mb or [cache] min_free_gb"),
        "{unknown}"
    );
}

#[test]
fn a_cache_limit_that_cannot_fit_is_warned() {
    use lr_cli::doctor::{cache_fit_note, runner_disk_checks, Status};
    use lr_proto::{RunnerInfo, RunnerKind, WireCapabilities};
    let note = cache_fit_note(100_000, 50_000, 153_600).unwrap();
    assert!(note.contains("max_size_gb 150 does not fit"), "{note}");
    assert!(note.contains("150000 MB"), "{note}");
    assert!(cache_fit_note(103_600, 50_000, 153_600).is_none());
    assert!(cache_fit_note(0, 50_000, 153_600).is_none());

    let runner = |online: bool, kind: Option<RunnerKind>| RunnerInfo {
        speed_milli: None,
        speed_manual: false,
        other_machine: false,
        zone: None,
        name: "r".into(),
        online,
        caps: WireCapabilities {
            bench: None,
            environment: None,
            os: None,
            secrets: Default::default(),
            job_env: Default::default(),
            platforms: Default::default(),
            mem_mb: 1,
            cpu: 1,
            disk_mb: 100_000,
            programs: Default::default(),
            tags: Default::default(),
            max_job_timeout_s: None,
            services: Default::default(),
            machine: None,
            accept_min_mem_mb: None,
            accept_min_free_disk_mb: None,
            cache_max_mb: Some(153_600),
            cache_used_mb: Some(50_000),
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
        kind,
        pool: None,
        can_start_now: None,
        busy: None,
        unmanaged: None,
        reconnecting: false,
    };
    let checks = runner_disk_checks(&[("b".to_string(), vec![runner(true, None)])], &[]);
    let found = find(&checks, "broker b runner r cache");
    assert_eq!(found.status, Status::Warn);
    let on_another_volume = |job: u64, cache: u64| {
        let mut r = runner(true, None);
        r.caps.disk_mb = job;
        r.caps.cache_free_mb = Some(cache);
        runner_disk_checks(&[("b".to_string(), vec![r])], &[])
            .into_iter()
            .filter(|c| c.name == "broker b runner r cache")
            .count()
    };
    assert_eq!(on_another_volume(26_000, 200_000), 0);
    assert_eq!(on_another_volume(1_000_000, 50_000), 1);
    let skipped = vec![(
        "b".to_string(),
        vec![
            runner(false, None),
            runner(true, Some(RunnerKind::Unmanaged)),
        ],
    )];
    assert!(runner_disk_checks(&skipped, &[]).is_empty());
}

#[tokio::test]
async fn the_start_warning_measures_the_cache_volume_and_names_a_failed_measurement() {
    use lr_abstractions::fakes::{FakeDiskSpace, MemoryFiles};
    use lr_cli::build::cache_fit_start_warning;
    let root = std::path::Path::new("/jobs");
    let files = MemoryFiles::new();
    files.put(&root.join("cache/c/f"), &vec![0; 3 * 1024 * 1024]);
    files.put(&root.join("workspace/f"), &vec![0; 5 * 1024 * 1024]);
    let free = |job: u64, cache: u64| {
        let disk = FakeDiskSpace::new();
        disk.set(root, job);
        disk.set(&root.join("cache"), cache);
        disk
    };
    let note = cache_fit_start_warning(&files, &free(100_000, 1_000), root, 1)
        .await
        .unwrap();
    assert!(note.contains("1000 MB free and 3 MB of cache"), "{note}");
    assert!(cache_fit_start_warning(&files, &free(10, 1_021), root, 1)
        .await
        .is_none());
    let unmeasured = cache_fit_start_warning(&files, &FakeDiskSpace::new(), root, 1)
        .await
        .unwrap();
    assert!(
        unmeasured.contains("max_size_gb is not checked"),
        "{unmeasured}"
    );
    assert!(unmeasured.contains("free space"), "{unmeasured}");
    files.fail(Some("access denied"));
    let failed = cache_fit_start_warning(&files, &free(10, 1_000), root, 1)
        .await
        .unwrap();
    assert!(failed.contains("max_size_gb is not checked"), "{failed}");
    assert!(failed.contains("access denied"), "{failed}");
}

mod unmanaged_doctor {
    use lr_cli::doctor::{unmanaged_checks, unmanaged_checks_in, HookFacts, OwnersCopy, Status};
    use lr_cli::os_service::Os;
    use lr_cli::unmanaged_hooks::{
        certainly_runs, hook_owner, hook_texts, Access, Account, HookFlags, OtherOwner,
    };
    use lr_core::{Timestamp, Zone};
    use lr_proto::{
        RunnerInfo, RunnerKind, UnmanagedInfo, UnmanagedKind, UnmanagedState, WireCapabilities,
    };
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    const NOW: u64 = 1_700_000_000_000;
    const DIR: &str = "/opt/runner";
    const EXE: &str = "/opt/lr/localrunner";

    struct Facts {
        files: BTreeMap<PathBuf, String>,
        denied: bool,
        env: bool,
        log: Vec<String>,
        log_error: Option<std::io::ErrorKind>,
        other: Option<OtherOwner>,
        copy: Option<OwnersCopy>,
        os: Os,
        elevated: bool,
    }

    impl Facts {
        fn complete() -> Facts {
            Facts {
                files: Facts::hooks(EXE, &HookFlags::default()),
                denied: false,
                env: true,
                log: Vec::new(),
                log_error: None,
                other: None,
                copy: None,
                os: Os::Linux,
                elevated: false,
            }
        }
    }

    impl Facts {
        fn hooks(exe: &str, flags: &HookFlags) -> BTreeMap<PathBuf, String> {
            hook_texts(Os::Linux, Path::new(DIR), Path::new(exe), "gh", flags).into()
        }

        fn edit(&mut self, from: &str, to: &str) {
            for text in self.files.values_mut() {
                *text = text.replace(from, to);
            }
        }
    }

    impl HookFacts for Facts {
        fn os(&self) -> Os {
            self.os
        }
        fn elevated(&self) -> bool {
            self.elevated
        }
        fn now(&self) -> Timestamp {
            Timestamp(NOW)
        }
        fn exe(&self) -> PathBuf {
            EXE.into()
        }
        fn flags(&self) -> HookFlags {
            HookFlags {
                state_dir: Some("/srv/state".into()),
                ..HookFlags::default()
            }
        }
        fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
            use std::io::{Error, ErrorKind};
            if self.denied {
                return Err(Error::new(ErrorKind::PermissionDenied, "denied"));
            }
            let text = self.files.get(path).ok_or(ErrorKind::NotFound)?;
            Ok(text.clone().into_bytes())
        }
        fn env_sets_both_hooks(&self, _: &Path) -> bool {
            self.env
        }
        fn other_owner(&self, _: &Path, _: Option<&Path>) -> Option<OtherOwner> {
            self.other.clone()
        }
        fn owners_copy(&self, _: &Path, _: &Path) -> Option<OwnersCopy> {
            self.copy.clone()
        }
        fn log_lines(&self, _: &Path) -> std::io::Result<Vec<String>> {
            match &self.log_error {
                Some(kind) => Err(std::io::Error::new(*kind, "denied")),
                None => Ok(self.log.clone()),
            }
        }
    }

    fn runner(seen: Option<u64>) -> RunnerInfo {
        RunnerInfo {
            speed_milli: None,
            speed_manual: false,
            other_machine: false,
            zone: Some(Zone::Local),
            name: "gh".into(),
            online: true,
            caps: WireCapabilities {
                bench: None,
                environment: None,
                os: None,
                secrets: Default::default(),
                job_env: Default::default(),
                platforms: Default::default(),
                mem_mb: 1,
                cpu: 1,
                disk_mb: 0,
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
            kind: Some(RunnerKind::Unmanaged),
            pool: None,
            can_start_now: None,
            busy: None,
            unmanaged: Some(UnmanagedInfo {
                kind: UnmanagedKind::Actions,
                dir: Some(DIR.into()),
                ttl_s: 7200,
                state: UnmanagedState::Idle,
                held_since: None,
                hooks_seen_at: seen.map(Timestamp),
                last_hook: None,
                label: None,
                freeze: None,
            }),
            reconnecting: false,
        }
    }

    #[test]
    fn doctor_warns_when_no_hook_was_seen() {
        let found = unmanaged_checks(&[runner(None)], &Facts::complete());
        let warn: Vec<_> = found.iter().filter(|c| c.status == Status::Warn).collect();
        assert_eq!(warn.len(), 1, "{found:?}");
        assert_eq!(
            warn[0].detail,
            "no hook has reached the broker yet; run: /opt/lr/localrunner unmanaged add gh --kind actions --dir /opt/runner --ttl 7200s --max-wait 3600s"
        );
    }

    #[tokio::test]
    async fn doctor_without_a_hub_reads_the_registrations_from_the_database() {
        use lr_abstractions::{BrokerStore, UnmanagedRow};
        let dir = crate::common::TempDir::new("doctor-hubless-hooks");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let layout = lr_cli::paths::Layout::new(state.clone(), dir.path().join("config"));
        let store = lr_store::SqliteBrokerStore::open(&state.join("broker.db")).unwrap();
        let row = UnmanagedRow {
            name: "gh".into(),
            kind: "actions".into(),
            dir: Some(dir.path().join("actions").display().to_string()),
            ttl_s: 60,
            registered_at: lr_core::Timestamp(1),
            last_hook_at: None,
            last_hook: None,
            label: None,
            freeze: "on".into(),
        };
        store.put_unmanaged(row).await.unwrap();
        drop(store);
        let found = lr_cli::doctor::checks(&layout).await;
        let gh: Vec<_> = found
            .iter()
            .filter(|c| c.name == "unmanaged runner gh")
            .collect();
        assert_eq!(gh.len(), 1, "{found:?}");
        assert_eq!(gh[0].status, Status::Warn);
        assert!(
            gh[0].detail.contains("missing")
                && gh[0].detail.contains("unmanaged add gh --kind actions"),
            "{}",
            gh[0].detail
        );
    }

    #[test]
    fn doctor_warns_when_hook_files_are_missing() {
        let mut facts = Facts::complete();
        facts
            .files
            .remove(Path::new("/opt/runner/hooks/job-started.sh"));
        facts.env = false;
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn);
        let d = &found[0].detail;
        let at = |p: &[&str]| {
            p.iter()
                .fold(Path::new(DIR).to_path_buf(), |a, s| a.join(s))
                .display()
                .to_string()
        };
        assert!(d.contains(&at(&["hooks", "job-started.sh"])), "{d}");
        assert!(!d.contains("job-completed"), "{d}");
        assert!(d.contains(&at(&[".env"])), "{d}");
        assert!(
            d.contains("/opt/lr/localrunner unmanaged add gh --kind actions --dir /opt/runner"),
            "{d}"
        );
    }

    fn only_warning(facts: &Facts) -> String {
        let found = unmanaged_checks(&[runner(Some(NOW))], facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn, "{found:?}");
        found[0].detail.clone()
    }

    #[test]
    fn doctor_warns_about_an_outdated_hook_with_a_command_that_keeps_its_settings() {
        let mut facts = Facts::complete();
        facts.files = Facts::hooks(
            EXE,
            &HookFlags {
                state_dir: Some("/srv/a b".into()),
                config_dir: Some("/srv/config".into()),
                max_wait: None,
            },
        );
        facts.edit(" --max-wait 3600s", "");
        let d = only_warning(&facts);
        assert!(d.contains("differ from what this version writes"), "{d}");
        assert!(
            d.ends_with("run: /opt/lr/localrunner --state-dir '/srv/a b' --config-dir '/srv/config' unmanaged add gh --kind actions --dir /opt/runner --ttl 7200s --max-wait 3600s"),
            "{d}"
        );
    }

    #[test]
    fn doctor_keeps_the_wait_of_the_hook_in_the_command() {
        let mut facts = Facts::complete();
        let flags = HookFlags {
            max_wait: Some(std::time::Duration::from_secs(900)),
            ..HookFlags::default()
        };
        facts.files = Facts::hooks("/old/localrunner", &flags);
        let d = only_warning(&facts);
        assert!(d.contains("another binary, /old/localrunner"), "{d}");
        assert!(d.ends_with("--ttl 7200s --max-wait 900s"), "{d}");
    }

    #[test]
    fn doctor_names_a_hook_that_is_not_generated_or_cannot_be_read() {
        let mut facts = Facts::complete();
        facts.edit("exit $?", "echo mine");
        let d = only_warning(&facts);
        assert!(d.contains("or it was edited"), "{d}");
        facts.denied = true;
        let d = only_warning(&facts);
        assert!(d.contains("cannot read") && d.contains("denied"), "{d}");
    }

    #[test]
    fn doctor_gives_the_directories_of_the_installation_when_no_hook_tells_them() {
        let mut facts = Facts::complete();
        facts.files.clear();
        let d = only_warning(&facts);
        assert!(
            d.contains("run: /opt/lr/localrunner --state-dir '/srv/state' unmanaged add gh"),
            "{d}"
        );
    }

    #[test]
    fn doctor_runs_the_command_as_the_owner_of_the_hook_files() {
        let mut facts = Facts::complete();
        facts.files = Facts::hooks("/old/localrunner", &HookFlags::default());
        facts.other = Some(OtherOwner {
            account: "ci".into(),
            copy: None,
        });
        let d = only_warning(&facts);
        assert!(
            d.ends_with("run: sudo -u ci -H /opt/lr/localrunner unmanaged add gh --kind actions --dir /opt/runner --ttl 7200s --max-wait 3600s"),
            "{d}"
        );
    }

    #[test]
    fn an_owner_without_an_account_gets_no_command_to_run_as_oneself() {
        let owner = hook_owner(1234, None, Path::new(EXE), false, None);
        assert_eq!(owner.account, Account::Uid(1234));
        assert_eq!(owner.copy, None);
        let mut facts = Facts::complete();
        facts.files = Facts::hooks("/old/localrunner", &HookFlags::default());
        facts.other = Some(owner);
        let d = only_warning(&facts);
        assert!(
            d.ends_with("run it as the owner of the files (uid 1234, which has no passwd entry), with a copy of localrunner that user can run and these arguments: unmanaged add gh --kind actions --dir /opt/runner --ttl 7200s --max-wait 3600s"),
            "{d}"
        );
        assert!(!d.contains(&format!("{EXE} unmanaged")), "{d}");
    }

    #[test]
    fn an_elevated_doctor_on_windows_says_who_runs_the_command() {
        let mut facts = Facts::complete();
        facts.os = Os::Windows;
        facts.files.clear();
        let plain = only_warning(&facts);
        assert!(!plain.contains("owns the runner directory"), "{plain}");
        facts.elevated = true;
        let d = only_warning(&facts);
        assert!(
            d.contains("run as the user who owns the runner directory: "),
            "{d}"
        );
        facts.denied = true;
        let all: Vec<String> = unmanaged_checks(&[runner(Some(NOW))], &facts)
            .into_iter()
            .map(|c| c.detail)
            .collect();
        assert!(
            all.iter()
                .any(|d| d.contains("as the OS user that owns the files run: ")),
            "{all:?}"
        );
    }

    #[test]
    fn doctor_names_the_owners_copy_when_the_owner_cannot_run_this_binary() {
        let mut facts = Facts::complete();
        facts.files = Facts::hooks("/home/ci/.local/bin/localrunner", &HookFlags::default());
        facts.other = Some(OtherOwner {
            account: "ci".into(),
            copy: Some("/home/ci/.local/bin/localrunner".into()),
        });
        let d = only_warning(&facts);
        assert!(
            d.contains("first update /home/ci/.local/bin/localrunner, the copy of ci, which may be unable to run /opt/lr/localrunner"),
            "{d}"
        );
        assert!(
            d.ends_with("run: sudo -u ci -H /home/ci/.local/bin/localrunner unmanaged add gh --kind actions --dir /opt/runner --ttl 7200s --max-wait 3600s"),
            "{d}"
        );
    }

    const CI_COPY: &str = "/home/ci/.local/bin/localrunner";

    fn hooks_of_another_user(copy: OwnersCopy) -> Facts {
        let mut facts = Facts::complete();
        facts.files = Facts::hooks(CI_COPY, &HookFlags::default());
        facts.other = Some(OtherOwner {
            account: "ci".into(),
            copy: Some(CI_COPY.into()),
        });
        facts.copy = Some(copy);
        facts
    }

    #[test]
    fn hooks_that_call_the_owners_copy_of_this_version_are_in_place() {
        for copy in [
            OwnersCopy::Identical,
            OwnersCopy::Version(env!("CARGO_PKG_VERSION").into()),
            OwnersCopy::Version("999.0.0".into()),
        ] {
            let facts = hooks_of_another_user(copy);
            let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!(found[0].status, Status::Ok, "{found:?}");
        }
    }

    #[test]
    fn an_older_copy_of_the_owner_is_to_be_updated() {
        let d = only_warning(&hooks_of_another_user(OwnersCopy::Version("0.0.1".into())));
        assert!(d.contains("version 0.0.1, older than"), "{d}");
        assert!(
            d.contains(&format!("sudo -u ci -H {CI_COPY} upgrade ")),
            "{d}"
        );
        assert!(!d.contains("unmanaged add"), "{d}");
    }

    #[test]
    fn an_unreadable_copy_of_the_owner_is_named_with_the_reason() {
        let d = only_warning(&hooks_of_another_user(OwnersCopy::Unread(
            "exit code 126".into(),
        )));
        assert!(
            d.contains("version could not be read (exit code 126)"),
            "{d}"
        );
        assert!(d.contains(&format!("`{CI_COPY} --version`")), "{d}");
        assert!(!d.contains("older than"), "{d}");
    }

    #[test]
    fn differing_hooks_of_another_user_are_written_again_with_the_owners_copy() {
        let mut facts = hooks_of_another_user(OwnersCopy::Identical);
        facts.edit(" --max-wait 3600s", "");
        let d = only_warning(&facts);
        assert!(d.contains("differ from what this version writes"), "{d}");
        assert!(
            d.ends_with(&format!("run: sudo -u ci -H {CI_COPY} unmanaged add gh --kind actions --dir /opt/runner --ttl 7200s --max-wait 3600s")),
            "{d}"
        );
    }

    #[test]
    fn a_binary_is_advised_to_another_user_only_when_the_user_certainly_runs_it() {
        let at = |owner, mode| Access {
            owner,
            mode,
            acl: false,
        };
        let runs = |last| certainly_runs(1001, &[at(0, 0o755), last]);
        assert!(runs(at(0, 0o755)));
        assert!(runs(at(1001, 0o700)));
        assert!(
            !runs(at(1001, 0o055)),
            "the owner class decides for the owner"
        );
        assert!(
            !runs(at(0, 0o705)),
            "the user may be in the group, which may not"
        );
        assert!(!runs(at(0, 0o750)), "the user may be outside the group");
        assert!(
            !runs(Access {
                acl: true,
                ..at(0, 0o755)
            }),
            "a list may deny what the bits allow"
        );
        assert!(!certainly_runs(1001, &[at(0, 0o700), at(0, 0o755)]));
    }

    fn line(ago_ms: u64, what: &str) -> String {
        format!(
            "{} slot acquire gh: {what}",
            lr_cli::commands::timefmt::format_time(Timestamp(NOW - ago_ms))
        )
    }

    #[test]
    fn doctor_quotes_the_oldest_line_of_the_last_day_as_the_cause() {
        let mut facts = Facts::complete();
        facts.log = vec![
            line(30 * 3_600_000, "too old to count"),
            line(3_600_000, "the broker cannot be reached"),
            line(1_800_000, "the release was not sent"),
        ];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn);
        let d = &found[0].detail;
        assert!(d.contains("the broker cannot be reached"), "{d}");
        assert!(!d.contains("the release was not sent"), "{d}");
        assert!(!d.contains("too old"), "{d}");
    }

    const WAITED: &str = "localrunner: waiting for the pool of gh: place 1 of 1 in the queue of this machine's broker, waited 0s; held by: ci/job-1";

    #[test]
    fn doctor_does_not_warn_about_a_hook_log_of_wait_lines_only() {
        let mut facts = Facts::complete();
        facts.log = vec![line(2_000_000, WAITED), line(1_000_000, WAITED)];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok, "{found:?}");
    }

    #[test]
    fn doctor_does_not_warn_about_a_wait_that_a_release_ended() {
        let ended = "localrunner: the wait for the slot of gh was ended by a slot release, which the end of its job sends; no slot is held";
        let mut facts = Facts::complete();
        facts.log = vec![line(2_000_000, WAITED), line(1_000_000, ended)];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok, "{found:?}");
    }

    #[test]
    fn doctor_does_not_warn_about_a_hook_whose_job_is_gone() {
        let mut facts = Facts::complete();
        facts.log = vec![
            line(2_000_000, "localrunner: the job of this hook no longer exists: nobody reads its output; the request is withdrawn"),
            line(1_000_000, "localrunner: the job of this hook no longer exists: nobody reads its output; the slot is released"),
        ];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok, "{found:?}");
    }

    #[test]
    fn doctor_quotes_a_failure_that_wait_lines_surround() {
        let failed = "the broker cannot be reached: refused; the job starts without a slot";
        let mut facts = Facts::complete();
        facts.log = vec![
            line(3_000_000, WAITED),
            line(2_000_000, failed),
            line(1_000_000, WAITED),
        ];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn);
        let d = &found[0].detail;
        assert!(d.contains(failed), "{d}");
        assert!(!d.contains("waiting for the pool"), "{d}");
    }

    #[test]
    fn doctor_quotes_a_failure_that_repeats_the_wait_message() {
        let failed = format!("the broker denied the slot: {WAITED}; the job starts without a slot");
        let mut facts = Facts::complete();
        facts.log = vec![line(1_000_000, &failed)];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn, "{found:?}");
        assert!(found[0].detail.contains(&failed), "{found:?}");
    }

    #[test]
    fn the_host_keeps_a_failure_that_more_than_a_mebibyte_of_wait_lines_follows() {
        use lr_cli::doctor::HostHookFacts;
        let dir = crate::common::TempDir::new("hook-log-waits");
        let log = dir.path().join("localrunner-hook.log");
        let failed = line(2_000_000, "the broker cannot be reached: refused");
        let waits = format!("{}\n", line(1_000_000, WAITED)).repeat(8000);
        assert!(waits.len() > 1024 * 1024);
        std::fs::write(&log, format!("{failed}\n{waits}")).unwrap();
        assert_eq!(HostHookFacts::default().log_lines(&log).unwrap(), [failed]);
    }

    #[test]
    fn doctor_warns_when_the_hook_log_cannot_be_read() {
        let mut facts = Facts::complete();
        facts.log_error = Some(std::io::ErrorKind::PermissionDenied);
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn);
        let d = &found[0].detail;
        assert!(
            d.contains("cannot read the hook log") && d.contains("denied"),
            "{d}"
        );
        assert!(d.contains("check that the file can be read"), "{d}");
    }

    #[test]
    fn the_host_reads_a_log_of_any_length_and_tells_a_missing_file_from_an_unreadable_one() {
        use lr_cli::doctor::HostHookFacts;
        let dir = crate::common::TempDir::new("hook-log");
        let log = dir.path().join("localrunner-hook.log");
        let host = HostHookFacts::default();
        assert!(host.log_lines(&log).unwrap().is_empty());
        let body: String = (0..450).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&log, body).unwrap();
        let lines = host.log_lines(&log).unwrap();
        assert_eq!(lines.len(), 450);
        assert_eq!(lines[0], "line 0");
        let folder = dir.path().join("a-folder");
        std::fs::create_dir(&folder).unwrap();
        assert!(host.log_lines(&folder).is_err());
    }

    #[test]
    fn doctor_ignores_a_log_that_holds_only_old_lines() {
        let mut facts = Facts::complete();
        facts.log = vec![line(25 * 3_600_000, "old"), "no time here".into()];
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok);
    }

    #[test]
    fn doctor_says_a_broker_is_unreachable_for_its_unmanaged_runners() {
        use lr_cli::doctor::unmanaged_unreachable_checks;
        let problems = vec![
            "broker local unreachable since 2026-12-04 10:00:00Z (the hub retries on its own)"
                .to_string(),
            "broker x is not known to this hub".to_string(),
        ];
        let found = unmanaged_unreachable_checks(&problems, &lr_cli::doctor::LocalUnmanaged::NoDb);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Warn);
        assert!(
            found[0].detail.contains("broker local unreachable since"),
            "{:?}",
            found[0]
        );
        assert!(
            found[0].detail.contains("unmanaged runners"),
            "{:?}",
            found[0]
        );
        assert!(
            unmanaged_unreachable_checks(&[], &lr_cli::doctor::LocalUnmanaged::NoDb).is_empty()
        );
    }

    async fn broker_db_with(rows: &[&str]) -> crate::common::TempDir {
        use lr_abstractions::{BrokerStore, UnmanagedRow};
        let dir = crate::common::TempDir::new("unmanaged-unreachable");
        let store = lr_store::SqliteBrokerStore::open(&dir.path().join("broker.db")).unwrap();
        for name in rows {
            store
                .put_unmanaged(UnmanagedRow {
                    name: (*name).into(),
                    kind: "github-actions".into(),
                    dir: None,
                    ttl_s: 60,
                    registered_at: Timestamp(NOW),
                    last_hook_at: None,
                    last_hook: None,
                    label: None,
                    freeze: "on".into(),
                })
                .await
                .unwrap();
        }
        drop(store);
        dir
    }

    fn problem_of(name: &str) -> String {
        format!("broker {name} unreachable since 2026-12-04 10:00:00Z (the hub retries on its own)")
    }

    fn layout_of(dir: &crate::common::TempDir) -> lr_cli::paths::Layout {
        lr_cli::paths::Layout::new(dir.path().to_path_buf(), dir.path().to_path_buf())
    }

    #[tokio::test]
    async fn doctor_names_unmanaged_runners_when_the_broker_is_unreachable() {
        let dir = broker_db_with(&["ci-a", "ci-b"]).await;
        let found = lr_cli::doctor::runner_listing_checks(
            &layout_of(&dir),
            Vec::new(),
            &[problem_of("local")],
        )
        .await;
        assert_eq!(found.len(), 1, "{found:?}");
        let d = &found[0].detail;
        assert!(d.contains("ci-a") && d.contains("ci-b"), "{d}");
        assert!(d.contains("unknown"), "{d}");
        assert!(!d.contains("if any"), "{d}");
    }

    #[tokio::test]
    async fn doctor_says_none_registered_when_the_unreachable_broker_has_no_unmanaged_rows() {
        let dir = broker_db_with(&[]).await;
        let found = lr_cli::doctor::runner_listing_checks(
            &layout_of(&dir),
            Vec::new(),
            &[problem_of("local")],
        )
        .await;
        let d = &found[0].detail;
        assert!(d.contains("none registered"), "{d}");
        assert!(!d.contains("if any"), "{d}");
    }

    #[tokio::test]
    async fn doctor_keeps_a_remote_broker_unknown_and_names_only_the_local_one() {
        let dir = broker_db_with(&["ci-a"]).await;
        let found = lr_cli::doctor::runner_listing_checks(
            &layout_of(&dir),
            Vec::new(),
            &[problem_of("vps"), problem_of("local")],
        )
        .await;
        assert_eq!(found.len(), 2, "{found:?}");
        let remote = &found[0].detail;
        assert!(remote.contains("broker vps"), "{remote}");
        assert!(
            !remote.contains("ci-a") && !remote.contains("none registered"),
            "{remote}"
        );
        assert!(remote.contains("another machine"), "{remote}");
        assert!(found[1].detail.contains("ci-a"), "{}", found[1].detail);
    }

    #[tokio::test]
    async fn doctor_says_the_names_are_unknown_when_there_is_no_broker_db_here() {
        let dir = crate::common::TempDir::new("unmanaged-no-db");
        let found = lr_cli::doctor::runner_listing_checks(
            &layout_of(&dir),
            Vec::new(),
            &[problem_of("local")],
        )
        .await;
        let d = &found[0].detail;
        assert!(d.contains("unknown") && d.contains("no broker.db"), "{d}");
        assert!(!d.contains("if any"), "{d}");
    }

    #[tokio::test]
    async fn doctor_leaves_an_older_schema_broker_db_unchanged_and_says_it_is_unsupported() {
        let dir = broker_db_with(&["ci-a"]).await;
        let db = dir.path().join("broker.db");
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
        }
        let before = std::fs::read(&db).unwrap();
        let found = lr_cli::doctor::runner_listing_checks(
            &layout_of(&dir),
            Vec::new(),
            &[problem_of("local")],
        )
        .await;
        assert_eq!(std::fs::read(&db).unwrap(), before);
        let d = &found[0].detail;
        assert!(
            d.contains("cannot be read") && d.contains("schema version 1"),
            "{d}"
        );
        let expected = lr_store::schema::BROKER.version.to_string();
        assert!(
            d.contains(&format!("not the {expected}"))
                && d.contains("start the broker once")
                && d.contains("upgrade this localrunner"),
            "{d}"
        );
    }

    #[test]
    fn a_broker_db_that_cannot_be_looked_at_is_not_reported_as_missing() {
        use lr_cli::doctor::{broker_db_presence, LocalUnmanaged};
        use std::io::{Error, ErrorKind};
        let db = Path::new("broker.db");
        assert_eq!(broker_db_presence(Ok(()), db), None);
        assert_eq!(
            broker_db_presence(Err(Error::from(ErrorKind::NotFound)), db),
            Some(LocalUnmanaged::NoDb)
        );
        let denied = broker_db_presence(Err(Error::from(ErrorKind::PermissionDenied)), db);
        let Some(LocalUnmanaged::Unreadable(why)) = denied else {
            panic!("{denied:?}")
        };
        assert!(
            why.contains("broker.db") && why.contains("permission denied"),
            "{why}"
        );
    }

    #[tokio::test]
    async fn doctor_names_the_cause_when_the_broker_db_cannot_be_read() {
        let dir = crate::common::TempDir::new("unmanaged-bad-db");
        std::fs::write(
            dir.path().join("broker.db"),
            b"this is not a database at all, just text",
        )
        .unwrap();
        let found = lr_cli::doctor::runner_listing_checks(
            &layout_of(&dir),
            Vec::new(),
            &[problem_of("local")],
        )
        .await;
        let d = &found[0].detail;
        assert!(d.contains("cannot be read"), "{d}");
        assert!(!d.contains("no broker.db"), "{d}");
    }

    #[test]
    fn doctor_does_not_warn_when_the_hook_log_has_not_been_written() {
        let facts = Facts::complete();
        assert!(facts.log.is_empty());
        let found = unmanaged_checks(&[runner(Some(NOW))], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok);
    }

    #[test]
    fn doctor_is_ok_when_hooks_were_seen_and_files_exist() {
        let found = unmanaged_checks(&[runner(Some(NOW))], &Facts::complete());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok);
        assert!(found[0].name.contains("gh"), "{:?}", found[0]);
        let mut managed = runner(None);
        managed.kind = Some(RunnerKind::Local);
        managed.unmanaged = None;
        assert!(unmanaged_checks(&[managed], &Facts::complete()).is_empty());
    }

    #[test]
    fn doctor_does_not_claim_files_in_place_for_a_runner_in_another_zone() {
        let mut remote = runner(Some(NOW));
        remote.zone = Some(Zone::Remote);
        let mut facts = Facts::complete();
        facts.files.clear();
        let found = unmanaged_checks(&[remote], &facts);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].status, Status::Ok);
        assert!(
            found[0]
                .detail
                .contains("local files not checked (runner is remote)")
                && !found[0].detail.contains("in place"),
            "{:?}",
            found[0]
        );
    }

    #[test]
    fn doctor_does_not_inspect_this_machine_for_a_local_zone_runner_of_a_remote_broker() {
        let mut facts = Facts::complete();
        facts.files.clear();
        facts.env = false;
        let remote = unmanaged_checks_in(&[("vps".to_string(), vec![runner(Some(NOW))])], &facts);
        assert_eq!(remote.len(), 1, "{remote:?}");
        assert_eq!(remote[0].status, Status::Ok);
        assert!(
            remote[0].detail.contains("local files not checked")
                && !remote[0].detail.contains("missing"),
            "{:?}",
            remote[0]
        );
        let local = unmanaged_checks_in(
            &[(lr_hub::LOCAL_BROKER.to_string(), vec![runner(Some(NOW))])],
            &facts,
        );
        assert!(
            local.iter().any(|c| c.detail.contains("missing")),
            "{local:?}"
        );
    }
}

#[test]
fn the_host_tells_one_volume_from_another() {
    use lr_abstractions::DiskSpace;
    use lr_cli::host::HostDiskSpace;
    let dir = std::env::temp_dir();
    let inside = dir.join("lr-no-such-folder").join("cache");
    assert_eq!(HostDiskSpace.same_volume(&dir, &inside), Some(true));
    if cfg!(target_os = "linux") {
        let proc = std::path::Path::new("/proc");
        assert_eq!(HostDiskSpace.same_volume(&dir, proc), Some(false));
    }
}

#[test]
fn doctor_knows_a_system_unit_localrunner_did_not_install() {
    use lr_cli::doctor::{autostart_check, AutostartFound};
    use lr_cli::os_service::launch::SystemUnit;
    let found = |running: Option<bool>, login: bool| AutostartFound {
        service: None,
        login,
        unit: Some(SystemUnit {
            name: "al-localrunner-runner-box.service".into(),
            running,
            runtime: false,
        }),
        linger: None,
        local_channel: false,
    };
    let c = autostart_check("box", &found(Some(true), false)).unwrap();
    assert_eq!(c.status, Status::Ok, "{c:?}");
    assert_eq!(
        c.detail,
        "system unit al-localrunner-runner-box.service (not installed by localrunner): starts \
         after a reboot"
    );
    let c = autostart_check("box", &found(Some(false), false)).unwrap();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(c.detail.contains("not running"), "{c:?}");
    let c = autostart_check("box", &found(Some(true), true)).unwrap();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert!(
        c.detail.contains("al-localrunner-runner-box.service"),
        "{c:?}"
    );
    assert!(c.detail.contains("autostart off runner box"), "{c:?}");
    assert!(!c.detail.contains("--service"), "{c:?}");
}

#[test]
fn doctor_warns_that_a_runtime_enabled_system_unit_does_not_survive_a_reboot() {
    use lr_cli::doctor::{autostart_check, AutostartFound};
    use lr_cli::os_service::launch::SystemUnit;
    let found = AutostartFound {
        service: None,
        login: false,
        unit: Some(SystemUnit {
            name: "al-localrunner-runner-box.service".into(),
            running: Some(true),
            runtime: true,
        }),
        linger: None,
        local_channel: false,
    };
    let c = autostart_check("box", &found).unwrap();
    assert_eq!(c.status, Status::Warn, "{c:?}");
    assert_eq!(
        c.detail,
        "system unit al-localrunner-runner-box.service (not installed by localrunner) is enabled \
         until the next reboot only (enabled-runtime) and does not start after one; to keep it: \
         sudo systemctl enable al-localrunner-runner-box.service"
    );
}

#[test]
fn doctor_keeps_the_runtime_warning_beside_the_other_warnings_of_a_system_unit() {
    use lr_cli::doctor::{autostart_check, AutostartFound};
    use lr_cli::os_service::launch::SystemUnit;
    let cases: [(bool, bool, &[&str]); 3] = [
        (true, true, &["autostart off runner box"]),
        (false, false, &["not running"]),
        (false, true, &["autostart off runner box", "not running"]),
    ];
    for (running, login, others) in cases {
        let found = AutostartFound {
            service: None,
            login,
            unit: Some(SystemUnit {
                name: "al-localrunner-runner-box.service".into(),
                running: Some(running),
                runtime: true,
            }),
            linger: None,
            local_channel: false,
        };
        let c = autostart_check("box", &found).unwrap();
        assert_eq!(c.status, Status::Warn, "{c:?}");
        for part in others
            .iter()
            .chain(&["enabled-runtime", "sudo systemctl enable al-localrunner"])
        {
            assert!(c.detail.contains(part), "{part}: {c:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doctor_names_the_version_that_did_not_pass() {
    let extra = "programs = { tool = { version = \"0.5.0\", check = \"exit 1\" } }\n";
    let (_dir, layout) = broker_and_runner_with("doctor-version", OTHER_USER, extra);
    let all = checks_with(&layout, false).await;
    assert!(
        all.iter().any(|c| c.detail.contains("program tool 0.5.0:")),
        "{all:?}"
    );
}

#[test]
fn a_unit_with_restart_always_is_warned_about() {
    use lr_cli::doctor::restart_always_check;
    use lr_cli::os_service::state::parse_restart_always;
    assert!(parse_restart_always("Restart=always\n"));
    assert!(!parse_restart_always("Restart=on-failure\n"));
    assert!(!parse_restart_always(""));
    let check = restart_always_check("box", "al-localrunner-runner-box.service", true).unwrap();
    assert_eq!(check.status, Status::Warn);
    assert!(
        check.detail.contains("Restart=always")
            && check.detail.contains("al-localrunner-runner-box.service"),
        "{check:?}"
    );
    assert_eq!(
        restart_always_check("box", "al-localrunner-runner-box.service", false),
        None
    );
}
