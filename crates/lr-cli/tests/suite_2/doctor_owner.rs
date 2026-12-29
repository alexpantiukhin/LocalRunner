use crate::common::TempDir;
use lr_cli::commands::confirm::Console;
use lr_cli::commands::rights::{ask_for_rights, doctor_args, Need, Session};
use lr_cli::commands::upgrade_hooks::{hooks_root, HostServices, NodeServices};
use lr_cli::config_edit::Elevator;
use lr_cli::doctor::{
    hub_runner_checks, hub_silent_checks, runner_checks, same_user_checks, Check, HostHookFacts,
    Status,
};
use lr_cli::os_service::Os;
use lr_cli::paths::{owner_of, service_root, Layout, Owner};
use lr_cli::unmanaged_hooks::{write_env, write_hooks_with, HookFlags};
use std::path::{Path, PathBuf};

fn alice(home: &Path) -> Owner {
    Owner {
        user: "alice".into(),
        principal: "1000".into(),
        home: home.to_path_buf(),
    }
}

fn default_of(home: &Path) -> PathBuf {
    home.join(".local/share/al-localrunner")
}

fn node(home: &Path) -> Layout {
    let root = default_of(home);
    std::fs::create_dir_all(&root).unwrap();
    Layout::owned_by(root.clone(), root, Some(alice(home)))
}

fn definition(owner: &Path) -> String {
    match Os::current() {
        Os::Windows => format!("Al.LocalRunner broker (installed from {})", owner.display()),
        Os::Linux => format!("# LocalRunnerOwner={}\n", owner.display()),
        Os::MacOs => format!(
            "<key>LocalRunnerOwner</key><string>{}</string>",
            owner.display()
        ),
    }
}

struct Services {
    broker: bool,
    definition: Option<String>,
    root: PathBuf,
    running: &'static [&'static str],
}

impl Services {
    fn new(broker: bool, definition: Option<&str>) -> Services {
        Services {
            broker,
            definition: definition.map(str::to_string),
            root: service_root(),
            running: &[],
        }
    }
}

impl NodeServices for Services {
    fn broker_installed(&self) -> bool {
        self.broker
    }
    fn broker_definition(&self) -> Option<String> {
        self.definition.clone()
    }
    fn broker_root(&self) -> PathBuf {
        self.root.clone()
    }
    fn runner_runs(&self, name: &str) -> bool {
        self.running.contains(&name)
    }
}

fn root_of(layout: &Layout, broker: bool, definition: Option<&str>) -> Option<PathBuf> {
    hooks_root(layout, &Services::new(broker, definition))
}

#[test]
fn root_works_for_the_owner_of_the_state_directory_and_nobody_else_does() {
    let account = |uid: u32| (uid == 1000).then(|| ("alice".into(), PathBuf::from("/home/alice")));
    let found = owner_of(0, 1000, account).unwrap();
    assert_eq!(found, alice(Path::new("/home/alice")));
    assert_eq!(owner_of(0, 0, account), None, "root's own installation");
    assert_eq!(owner_of(1001, 1000, account), None, "an ordinary user");
    assert_eq!(owner_of(0, 1002, account), None, "a uid without an account");
}

#[test]
fn the_default_directory_of_the_owner_reaches_the_broker_service_under_another_home() {
    let dir = TempDir::new("owner-layout");
    let root = default_of(dir.path());
    let as_root = Layout::owned_by(root.clone(), root.clone(), None);
    assert!(
        !as_root.broker_is_service_with(true),
        "the home of this process alone does not make it a default directory"
    );
    let owned = node(dir.path());
    assert!(owned.broker_is_service_with(true));
    assert_eq!(owned.default_root(), Some(root));
    let elsewhere = dir.path().join("other");
    let other = Layout::owned_by(elsewhere.clone(), elsewhere, Some(alice(dir.path())));
    assert!(!other.broker_is_service_with(true));
}

#[test]
fn the_hooks_are_looked_up_in_the_database_of_the_broker_service_of_the_owner() {
    let dir = TempDir::new("owner-hooks");
    let layout = node(dir.path());
    let own = definition(&layout.root);
    assert_eq!(root_of(&layout, true, Some(&own)), Some(service_root()));
    std::fs::write(layout.root.join("broker.db"), b"").unwrap();
    assert_eq!(root_of(&layout, true, None), Some(service_root()));
    assert_eq!(
        root_of(&layout, false, None),
        Some(layout.root.clone()),
        "a broker of the user keeps its database in the state directory"
    );
}

#[test]
fn an_installation_without_a_role_beside_the_service_of_another_has_no_hooks_to_check() {
    let dir = TempDir::new("owner-no-role");
    let foreign = definition(&dir.path().join("bob"));
    let layout = node(dir.path());
    assert_eq!(root_of(&layout, true, Some(&foreign)), None);
    assert_eq!(root_of(&layout, false, None), None, "no service at all");
    assert_eq!(
        root_of(&layout, true, None),
        None,
        "a service definition that names no owner"
    );
    assert_eq!(root_of(&layout, true, Some("[Service]\n")), None);
    std::fs::write(layout.root.join("hub.db"), b"").unwrap();
    assert_eq!(
        root_of(&layout, true, Some(&foreign)),
        Some(service_root()),
        "its hub uses the broker service"
    );
    std::fs::remove_file(layout.root.join("hub.db")).unwrap();
    std::fs::create_dir_all(layout.runner_dir("r1")).unwrap();
    assert_eq!(root_of(&layout, true, Some(&foreign)), Some(service_root()));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_elevated_doctor_judges_the_same_user_rule_for_the_owner() {
    use lr_cli::doctor::{checks_with, Status};
    let dir = TempDir::new("owner-same-user");
    let root = dir.path().join("state");
    std::fs::create_dir_all(root.join("runner/r1")).unwrap();
    std::fs::write(
        root.join("runner/r1/runner.toml"),
        "mem_mb = 1024\ncpu = 1\n",
    )
    .unwrap();
    std::fs::write(
        root.join("policy.toml"),
        "[[local_user]]\nname = \"alice\"\n",
    )
    .unwrap();
    let refused = |all: &[lr_cli::doctor::Check]| {
        all.iter()
            .any(|c| c.name == "runner r1 and broker user" && c.status == Status::Fail)
    };
    let stranger = Layout::owned_by(root.clone(), root.clone(), None);
    assert!(refused(&checks_with(&stranger, true).await));
    let owned = Layout::owned_by(root.clone(), root, Some(alice(dir.path())));
    let all = checks_with(&owned, true).await;
    assert!(!refused(&all), "{all:?}");
}

struct Never;

impl Elevator for Never {
    fn run_elevated(&self, _exe: &Path, _args: &[String]) -> Result<i32, String> {
        panic!("nothing is elevated without a terminal")
    }
}

#[test]
fn without_a_terminal_doctor_names_the_command_for_the_installation_of_the_user() {
    let layout = Layout::owned_by(
        "/home/alice/state".into(),
        "/home/alice/config".into(),
        None,
    );
    let mut input = std::io::Cursor::new(Vec::new());
    let mut out = Vec::new();
    let said = ask_for_rights(
        &Need {
            what: "doctor --elevate",
            why: "read",
        },
        &Session {
            elevated: false,
            child: false,
            dry_run: false,
            no_elevate: false,
        },
        &doctor_args(&layout, true),
        &mut Console {
            terminal: false,
            input: &mut input,
            out: &mut out,
        },
        &Never,
        Os::Linux,
        Path::new("/home/alice/.local/bin/localrunner"),
        &mut Vec::new(),
    )
    .unwrap_err()
    .replace('\'', "");
    assert!(
        said.ends_with(
            "run: sudo /home/alice/.local/bin/localrunner --state-dir /home/alice/state --config-dir /home/alice/config doctor --json"
        ),
        "{said}"
    );
    assert!(!doctor_args(&layout, false).contains(&"--json".to_string()));
}

async fn service_with_an_unmanaged_runner(root: &Path, dir: &Path) {
    database_with_an_unmanaged_runner(root, "gh", dir).await;
}

async fn database_with_an_unmanaged_runner(root: &Path, name: &str, dir: &Path) {
    use lr_abstractions::{BrokerStore, UnmanagedRow};
    std::fs::create_dir_all(root).unwrap();
    let store = lr_store::SqliteBrokerStore::open(&root.join("broker.db")).unwrap();
    let row = UnmanagedRow {
        name: name.into(),
        kind: "actions".into(),
        dir: Some(dir.display().to_string()),
        ttl_s: 60,
        registered_at: lr_core::Timestamp(1),
        last_hook_at: None,
        last_hook: None,
        label: None,
        freeze: "on".into(),
    };
    store.put_unmanaged(row).await.unwrap();
}

#[tokio::test]
async fn doctor_reports_the_hooks_registered_in_the_database_of_the_broker_service() {
    let dir = TempDir::new("owner-service-db");
    let layout = node(dir.path());
    let actions = dir.path().join("actions");
    std::fs::create_dir_all(&actions).unwrap();
    let services = Services {
        root: dir.path().join("service"),
        ..Services::new(true, Some(&definition(&layout.root)))
    };
    service_with_an_unmanaged_runner(&services.root, &actions).await;
    let flags = HookFlags::of_layout(&layout, layout.default_root().as_deref());
    assert_eq!(flags.state_dir, None, "the hooks run as the owner");
    let facts = HostHookFacts {
        flags: flags.clone(),
    };

    let missing = hub_silent_checks(&layout, &services, &facts, false);
    assert!(!missing.is_empty());
    assert!(
        missing
            .iter()
            .all(|c| c.name == "unmanaged runner gh" && c.status == Status::Warn),
        "{missing:?}"
    );

    let exe = std::env::current_exe().unwrap();
    let files = write_hooks_with(Os::current(), &actions, &exe, "gh", &flags).unwrap();
    write_env(&actions, &files).unwrap();
    let found = hub_silent_checks(&layout, &services, &facts, false);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].name, "unmanaged runner gh");
    assert_eq!(found[0].status, Status::Ok, "{found:?}");
    assert_eq!(found[0].detail, "hook files in place");
}

#[tokio::test]
async fn doctor_is_silent_about_a_service_database_when_the_installation_has_no_role() {
    let dir = TempDir::new("owner-service-unreadable");
    let layout = node(dir.path());
    let root = dir.path().join("service");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("broker.db"), "not a database, only a text").unwrap();
    for definition in [None, Some(definition(&dir.path().join("bob")))] {
        let services = Services {
            root: root.clone(),
            ..Services::new(true, definition.as_deref())
        };
        let found = hub_silent_checks(&layout, &services, &HostHookFacts::default(), false);
        assert!(found.is_empty(), "{found:?}");
    }
    let services = Services {
        root,
        ..Services::new(true, Some(&definition(&layout.root)))
    };
    let found = hub_silent_checks(&layout, &services, &HostHookFacts::default(), false);
    assert!(
        found.iter().any(|c| c.detail.contains("were not checked")),
        "the owner of the service is told: {found:?}"
    );
}

fn role_less_node(dir: &Path) -> (Layout, Services) {
    let layout = node(dir);
    let services = Services {
        root: dir.join("service"),
        ..Services::new(true, Some(&definition(&dir.join("bob"))))
    };
    std::fs::create_dir_all(&services.root).unwrap();
    (layout, services)
}

async fn elevated_checks(layout: &Layout, services: &Services) -> Vec<Check> {
    hub_runner_checks(layout, services, &HostHookFacts::default(), true, None).await
}

#[tokio::test]
async fn an_elevated_doctor_without_a_role_reports_every_registered_runner_of_the_node() {
    let dir = TempDir::new("owner-node-runners");
    let (layout, services) = role_less_node(dir.path());
    service_with_an_unmanaged_runner(&services.root, &dir.path().join("actions")).await;
    let found = elevated_checks(&layout, &services).await;
    assert!(
        !found.is_empty() && found.iter().all(|c| c.name == "unmanaged runner gh"),
        "{found:?}"
    );
}

#[tokio::test]
async fn an_elevated_doctor_says_why_it_checked_no_runner_of_the_node() {
    let dir = TempDir::new("owner-node-reason");
    let (layout, services) = role_less_node(dir.path());
    let one = |found: Vec<Check>, status: Status, text: &str| {
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].name, "unmanaged runners", "{found:?}");
        assert_eq!(found[0].status, status, "{found:?}");
        assert!(found[0].detail.contains(text), "{text}: {found:?}");
        found[0].detail.clone()
    };
    one(
        elevated_checks(&layout, &services).await,
        Status::Ok,
        "no broker.db",
    );
    drop(lr_store::SqliteBrokerStore::open(&services.root.join("broker.db")).unwrap());
    one(
        elevated_checks(&layout, &services).await,
        Status::Ok,
        "none registered",
    );
    std::fs::write(
        services.root.join("broker.db"),
        "not a database, only a text",
    )
    .unwrap();
    let detail = one(
        elevated_checks(&layout, &services).await,
        Status::Warn,
        "were not checked (",
    );
    assert!(!detail.contains("--elevate"), "{detail}");
}

#[tokio::test]
async fn doctor_says_why_when_the_hub_does_not_list_the_runners() {
    let dir = TempDir::new("owner-node-listing");
    let (layout, services) = role_less_node(dir.path());
    let refused = || Some(Err("the hub closed the channel".to_string()));
    for elevated in [false, true] {
        let found = hub_runner_checks(
            &layout,
            &services,
            &HostHookFacts::default(),
            elevated,
            refused(),
        )
        .await;
        assert!(
            found.iter().any(|c| c.status != Status::Fail
                && (c.detail.contains("the hub closed the channel")
                    || c.detail.contains("no broker.db"))),
            "{elevated}: {found:?}"
        );
    }
}

#[tokio::test]
async fn an_elevated_doctor_reads_the_database_when_the_hub_lists_no_broker_of_this_node() {
    let dir = TempDir::new("owner-node-remote");
    let (layout, services) = role_less_node(dir.path());
    service_with_an_unmanaged_runner(&services.root, &dir.path().join("actions")).await;
    let listed = Some(Ok((vec![("vps".to_string(), Vec::new())], Vec::new())));
    let found =
        hub_runner_checks(&layout, &services, &HostHookFacts::default(), true, listed).await;
    assert!(
        found.iter().any(|c| c.name == "unmanaged runner gh"),
        "{found:?}"
    );
}

async fn own_broker_beside_the_service(dir: &Path) -> (Layout, Services) {
    let root = dir.join("own");
    let layout = Layout::owned_by(root.clone(), root.clone(), Some(alice(dir)));
    database_with_an_unmanaged_runner(&root, "own", &dir.join("own-actions")).await;
    let services = Services {
        root: dir.join("service"),
        ..Services::new(true, Some(&definition(&dir.join("bob"))))
    };
    service_with_an_unmanaged_runner(&services.root, &dir.join("actions")).await;
    (layout, services)
}

fn named(found: &[Check], name: &str) -> bool {
    found.iter().any(|c| c.name == name)
}

#[tokio::test]
async fn an_elevated_doctor_reads_the_service_database_beside_the_one_of_its_own_broker() {
    let dir = TempDir::new("owner-two-brokers");
    let (layout, services) = own_broker_beside_the_service(dir.path()).await;
    let local = || Some(Ok((vec![("local".to_string(), Vec::new())], Vec::new())));
    let silent = elevated_checks(&layout, &services).await;
    assert!(
        named(&silent, "unmanaged runner own") && named(&silent, "unmanaged runner gh"),
        "{silent:?}"
    );
    let facts = HostHookFacts::default();
    let listed = hub_runner_checks(&layout, &services, &facts, true, local()).await;
    assert!(named(&listed, "unmanaged runner gh"), "{listed:?}");
    assert!(!named(&listed, "unmanaged runner own"), "{listed:?}");
    let ordinary = hub_runner_checks(&layout, &services, &facts, false, local()).await;
    assert!(!named(&ordinary, "unmanaged runner gh"), "{ordinary:?}");
}

#[tokio::test]
async fn doctor_reports_the_hub_error_beside_what_the_databases_say() {
    let dir = TempDir::new("owner-hub-error");
    let (layout, services) = own_broker_beside_the_service(dir.path()).await;
    let refused = Some(Err("the hub closed the channel".to_string()));
    let found =
        hub_runner_checks(&layout, &services, &HostHookFacts::default(), true, refused).await;
    assert!(named(&found, "unmanaged runner gh"), "{found:?}");
    assert!(
        found
            .iter()
            .any(|c| c.status == Status::Warn && c.detail.contains("the hub closed the channel")),
        "{found:?}"
    );
}

#[tokio::test]
async fn doctor_reports_no_unset_secret_for_a_runner_whose_service_runs() {
    let dir = TempDir::new("owner-secret");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let runner = layout.runner_dir("box450");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::write(
        runner.join("runner.toml"),
        format!(
            "mem_mb = 1024\ncpu = 1\n{}\n[secret.token]\nfrom = \"env:LR_SURELY_UNSET_VARIABLE\"\n",
            crate::common::env_path_toml()
        ),
    )
    .unwrap();
    let mut services = Services::new(false, None);
    let unset = |all: &[lr_cli::doctor::Check]| all.iter().any(|c| c.detail.contains("is not set"));
    let stopped = runner_checks(&layout, &services).await;
    assert!(unset(&stopped), "{stopped:?}");
    services.running = &["box450"];
    let running = runner_checks(&layout, &services).await;
    assert!(!running.is_empty());
    assert!(!unset(&running), "{running:?}");
}

#[test]
fn a_runner_beside_the_broker_service_of_the_owner_is_not_said_to_refuse_to_start() {
    let dir = TempDir::new("owner-no-false-fail");
    let layout = node(dir.path());
    let runner = layout.runner_dir("r1");
    std::fs::create_dir_all(&runner).unwrap();
    std::fs::write(runner.join("runner.toml"), "mem_mb = 1024\ncpu = 1\n").unwrap();
    std::fs::write(
        layout.config_file("policy.toml"),
        "[listen]\naddress = \"127.0.0.1:0\"\n",
    )
    .unwrap();
    let found = same_user_checks(&layout, &Services::new(true, None));
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn only_doctor_takes_the_owner_of_the_state_directory() {
    let dir = TempDir::new("owner-scope");
    let root = default_of(dir.path());
    std::fs::create_dir_all(&root).unwrap();
    let plain = Layout::new(root.clone(), root.clone());
    assert_eq!(plain.owner(), None);
    assert_eq!(plain.of_owner(None), plain);
    let owned = plain.of_owner(Some(alice(dir.path())));
    assert_eq!(owned, node(dir.path()));
    assert!(!HostServices.runner_runs("lr-surely-no-such-runner"));
}
