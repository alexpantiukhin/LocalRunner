use lr_cli::os_service::autostart::{raise_before_start, raise_entries};
use lr_cli::os_service::plans::{
    autostart_off, autostart_on, definition_owner, install_service, install_service_no_start,
    install_service_undo, owned_by_another, restart_runner_service, start_service, task_name,
    uninstall_service, update_service, with_open_files, AutostartInputs, Entry, ServiceInputs,
};
use lr_cli::os_service::runner_service::{self, RunnerServiceInputs};
use lr_cli::os_service::trust::{judge_service_binary, Facts};
use lr_cli::os_service::{
    apply_all, apply_or_undo, ensure_local_user, service_account, Action, Os, OsSystem, System,
    Tolerate,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

const ALL: [Os; 3] = [Os::Windows, Os::Linux, Os::MacOs];

fn inputs(os: Os) -> ServiceInputs {
    ServiceInputs {
        os,
        exe: PathBuf::from("/home/alex/.local/bin/localrunner"),
        binary: PathBuf::from("/usr/local/libexec/al-localrunner/localrunner"),
        root: PathBuf::from("/var/lib/al-localrunner"),
        configs: PathBuf::from("/home/alex/.local/share/al-localrunner"),
        user: "alex".into(),
        owner: Some(PathBuf::from("/home/alex/.local/share/al-localrunner")),
    }
}

fn runs(plan: &[Action]) -> Vec<String> {
    plan.iter()
        .filter_map(|a| match a {
            Action::Run { program, args, .. } => Some(format!("{program} {}", args.join(" "))),
            _ => None,
        })
        .collect()
}

fn written(plan: &[Action]) -> Vec<(PathBuf, String)> {
    plan.iter()
        .filter_map(|a| match a {
            Action::WriteFile { path, contents } | Action::WriteUtf16 { path, contents } => {
                Some((path.clone(), contents.clone()))
            }
            _ => None,
        })
        .collect()
}

fn position(plan: &[Action], what: impl Fn(&Action) -> bool) -> Vec<usize> {
    plan.iter()
        .enumerate()
        .filter(|(_, a)| what(a))
        .map(|(i, _)| i)
        .collect()
}

#[test]
fn broker_service_runs_under_its_own_unprivileged_account_on_every_os() {
    for os in ALL {
        let plan = install_service(&inputs(os));
        let account = service_account(os);
        let text = format!("{:?}", plan);
        assert!(
            !text.contains("LocalSystem") && !text.contains("User=root"),
            "{os:?}"
        );
        assert!(
            plan.contains(&Action::EnsureLocalUser {
                policy: Path::new("/var/lib/al-localrunner").join("policy.toml"),
                user: "alex".into(),
            }),
            "{os:?}: the installing user is not admitted"
        );
        let from = PathBuf::from("/home/alex/.local/bin/localrunner");
        let to = PathBuf::from("/usr/local/libexec/al-localrunner/localrunner");
        assert!(plan.contains(&match os {
            Os::Windows => Action::Copy { from, to },
            Os::Linux | Os::MacOs => Action::ReplaceBinary { from, to },
        }));
        let runs = runs(&plan);
        match os {
            Os::Windows => {
                assert!(account.starts_with(r"NT SERVICE\"));
                let create = runs
                    .iter()
                    .find(|r| r.starts_with("sc.exe create"))
                    .unwrap();
                assert!(create.contains(&format!("obj= {account}")), "{create}");
                assert!(
                    create.contains("broker run --service --state-dir"),
                    "{create}"
                );
                assert!(runs.contains(&"sc.exe failureflag AlLocalRunnerBroker 1".to_string()));
                assert!(runs.contains(
                    &"sc.exe failure AlLocalRunnerBroker reset= 86400 actions= restart/5000"
                        .to_string()
                ));
                assert!(
                    !runs.iter().any(|r| r.starts_with("icacls")),
                    "the DACL is set whole, not patched with icacls: {runs:?}"
                );
            }
            Os::Linux => {
                assert!(runs
                    .iter()
                    .any(|r| r.starts_with("useradd --system") && r.ends_with(account)));
                assert!(runs.iter().any(|r| r == "usermod -aG al-localrunner alex"));
                assert!(runs
                    .iter()
                    .any(|r| r
                        == &format!("chown -R {account}:al-localrunner /var/lib/al-localrunner")));
                assert!(runs.contains(&"chmod -R go-rwx /var/lib/al-localrunner".to_string()));
                assert!(runs.contains(&"chmod 0700 /var/lib/al-localrunner".to_string()));
                let (path, unit) = written(&plan).pop().unwrap();
                assert_eq!(
                    path,
                    PathBuf::from("/etc/systemd/system/al-localrunner-broker.service")
                );
                assert!(unit.contains(&format!("User={account}")), "{unit}");
                assert!(unit.contains("UMask=0077"), "{unit}");
                assert!(
                    unit.contains("Restart=on-failure\nRestartSec=5\n"),
                    "{unit}"
                );
                assert!(unit.contains("RuntimeDirectory=al-localrunner"), "{unit}");
                assert!(unit.contains("\"broker\" \"run\" \"--service\""), "{unit}");
                assert!(runs
                    .iter()
                    .any(|r| r == "systemctl enable --now al-localrunner-broker.service"));
            }
            Os::MacOs => {
                assert!(plan.iter().any(|a| matches!(
                    a,
                    Action::EnsureMacAccount { name, .. } if name == account
                )));
                assert!(runs.contains(&"chmod 0710 /var/lib/al-localrunner".to_string()));
                let ipc = Path::new("/var/lib/al-localrunner").join("ipc");
                assert!(runs.contains(&format!("chmod 0750 {}", ipc.display())));
                let (path, daemon) = written(&plan).pop().unwrap();
                assert!(path.starts_with("/Library/LaunchDaemons"));
                assert!(daemon.contains(&format!("<string>{account}</string>")));
                assert!(daemon.contains("<key>Umask</key>\n  <integer>63</integer>"));
                assert!(
                    daemon.contains(
                        "<key>KeepAlive</key>\n  <true/>\n  <key>ThrottleInterval</key>\n  <integer>5</integer>"
                    ),
                    "{daemon}"
                );
                assert!(runs
                    .iter()
                    .any(|r| r.starts_with("launchctl bootstrap system")));
            }
        }
    }
}

#[test]
fn the_state_directory_is_checked_and_closed_before_any_configuration_goes_in() {
    for os in ALL {
        let plan = install_service(&inputs(os));
        let secured = position(&plan, |a| {
            matches!(a, Action::SecureServiceDir { path, account }
                if path == Path::new("/var/lib/al-localrunner") && account == service_account(os))
        });
        let writes = position(&plan, |a| {
            matches!(
                a,
                Action::CopyIfMissing { .. } | Action::EnsureLocalUser { .. }
            )
        });
        assert!(!secured.is_empty(), "{os:?}");
        assert_eq!(writes.len(), 3, "{os:?}");
        assert!(secured[0] < writes[0], "{os:?}: {plan:#?}");
        assert!(
            !plan.iter().any(
                |a| matches!(a, Action::CreateDir(p) if p == Path::new("/var/lib/al-localrunner"))
            ),
            "{os:?}: the directory is only created by the check"
        );
        if os == Os::Windows {
            let runs = runs(&plan);
            let create = runs
                .iter()
                .find(|r| r.starts_with("sc.exe create"))
                .unwrap();
            assert!(create.contains("start= demand"), "{create}");
            let auto = position(&plan, |a| {
                matches!(a, Action::Run { program, args, .. }
                    if program == "sc.exe" && args.join(" ") == "config AlLocalRunnerBroker start= auto")
            });
            let started = position(
                &plan,
                |a| matches!(a, Action::Run { program, args, .. } if program == "sc.exe" && args[0] == "start"),
            );
            assert_eq!(auto.len(), 1);
            assert!(
                *secured.last().unwrap() < auto[0] && auto[0] < started[0],
                "the service starts at boot only once everything passed: {plan:#?}"
            );
            let created = position(
                &plan,
                |a| matches!(a, Action::Run { program, args, .. } if program == "sc.exe" && args[0] == "create"),
            );
            assert!(
                created[0] < secured[0],
                "the service account exists before the directory is given to it"
            );
            assert!(
                *secured.last().unwrap() > *writes.last().unwrap(),
                "copied files end up owned by the service"
            );
        }
    }
}

#[test]
fn a_failed_install_removes_only_a_service_it_registered() {
    let undo = install_service_undo(Os::Windows, false);
    assert_eq!(
        runs(&undo),
        vec![
            "sc.exe stop AlLocalRunnerBroker".to_string(),
            "sc.exe delete AlLocalRunnerBroker".to_string()
        ]
    );
    for a in &undo {
        assert!(
            matches!(
                a,
                Action::Run {
                    tolerate: Tolerate::Anything,
                    ..
                }
            ),
            "{a}"
        );
    }
    assert!(install_service_undo(Os::Windows, true).is_empty());
    assert!(install_service_undo(Os::Linux, false).is_empty());
    assert!(install_service_undo(Os::MacOs, false).is_empty());
}

struct Failing {
    done: RefCell<Vec<String>>,
}

impl System for Failing {
    fn apply(&self, action: &Action) -> Result<(), String> {
        self.done.borrow_mut().push(action.to_string());
        match action {
            Action::SecureServiceDir { .. } => Err("someone else owns it".into()),
            _ => Ok(()),
        }
    }
}

#[test]
fn a_rejected_directory_leaves_no_service_registered() {
    let plan = install_service(&inputs(Os::Windows));
    let undo = install_service_undo(Os::Windows, false);
    let system = Failing {
        done: RefCell::new(Vec::new()),
    };
    let err = apply_or_undo(&system, &plan, &undo).unwrap_err();
    assert!(err.contains("someone else owns it"), "{err}");
    let done = system.done.into_inner();
    let tail: Vec<String> = undo.iter().map(|a| a.to_string()).collect();
    assert!(done.ends_with(&tail), "{done:#?}");
    assert!(!done.iter().any(|d| d.contains("start= auto")), "{done:#?}");

    let ok = Failing {
        done: RefCell::new(Vec::new()),
    };
    let quiet: Vec<Action> = plan
        .iter()
        .filter(|a| !matches!(a, Action::SecureServiceDir { .. }))
        .cloned()
        .collect();
    apply_or_undo(&ok, &quiet, &undo).unwrap();
    assert_eq!(
        ok.done.into_inner().len(),
        quiet.len(),
        "no undo on success"
    );
}

#[test]
fn removing_the_service_keeps_state_and_tolerates_a_missing_service() {
    let binary = Path::new("/usr/local/libexec/al-localrunner/localrunner");
    for os in ALL {
        let plan = uninstall_service(os, binary);
        assert!(
            !plan.iter().any(|a| matches!(a, Action::RemoveDirAll(_))),
            "{os:?}"
        );
        assert_eq!(plan.last(), Some(&Action::RemoveFile(binary.to_path_buf())));
        for a in &plan {
            if let Action::Run {
                tolerate, program, ..
            } = a
            {
                assert_eq!(
                    tolerate == &Tolerate::Nothing,
                    program == "icacls",
                    "{os:?}: a right that is not taken back is reported, the rest is tolerated: {a}"
                );
            }
        }
    }
}

fn autostart(os: Os, entry: Entry) -> AutostartInputs {
    AutostartInputs {
        os,
        exe: PathBuf::from("/opt/bin/localrunner"),
        entry,
        state_dir: PathBuf::from("/home/alex/state & more"),
        config_dir: None,
        home: PathBuf::from("/home/alex"),
        uid: 1000,
        user: r"PC\alex".into(),
        principal: "S-1-5-21-1-2-3-1001".into(),
    }
}

#[test]
fn windows_autostart_is_a_logon_task_of_the_user_restarted_on_failure_without_a_window() {
    let runner = autostart(Os::Windows, Entry::Runner(Some("box".into())));
    let plan = autostart_on(&runner);
    let (file, task) = written(&plan).pop().unwrap();
    assert_eq!(
        file,
        Path::new("/home/alex/state & more").join("autostart-runner-box.xml")
    );
    assert!(matches!(plan[0], Action::WriteUtf16 { .. }));
    let launcher = format!(
        "<Command>{}</Command>",
        Path::new("/opt/bin/localrunner")
            .with_file_name("localrunnerw.exe")
            .display()
    );
    assert!(task.contains(&launcher), "{task}");
    for part in [
        "<LogonTrigger>",
        r"<UserId>PC\alex</UserId>",
        "<LogonType>InteractiveToken</LogonType>",
        "<RunLevel>LeastPrivilege</RunLevel>",
        "<RestartOnFailure>\n      <Interval>PT1M</Interval>\n      <Count>999</Count>\n    </RestartOnFailure>",
        "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
        "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
        "<Arguments>runner run --name box --background --state-dir &quot;/home/alex/state &amp; more&quot;</Arguments>",
    ] {
        assert!(task.contains(part), "{part} missing in {task}");
    }
    let runs = runs(&plan);
    assert_eq!(
        runs,
        vec![format!(
            "schtasks /Create /TN Al.LocalRunner runner-box S-1-5-21-1-2-3-1001 /XML {} /F",
            file.display()
        )]
    );
    assert_eq!(plan.last(), Some(&Action::RemoveFile(file)));
    let off = autostart_off(&runner);
    assert_eq!(
        off,
        vec![Action::Run {
            program: "schtasks".into(),
            args: [
                "/Delete",
                "/TN",
                "Al.LocalRunner runner-box S-1-5-21-1-2-3-1001",
                "/F"
            ]
            .map(String::from)
            .to_vec(),
            tolerate: Tolerate::Anything,
        }]
    );
    let hub = autostart_off(&autostart(Os::Windows, Entry::Hub));
    assert!(runs_of(&hub)[0].contains("Al.LocalRunner hub S-1-5-21-1-2-3-1001"));
    let other = AutostartInputs {
        user: r"PC\bob".into(),
        principal: "S-1-5-21-1-2-3-1002".into(),
        ..autostart(Os::Windows, Entry::Runner(Some("box".into())))
    };
    assert_ne!(task_name(&runner), task_name(&other));
    assert!(!runs_of(&autostart_off(&other))[0].contains("1001"));
}

fn runs_of(plan: &[Action]) -> Vec<String> {
    runs(plan)
}

#[test]
fn unix_autostart_starts_the_role_as_the_user_at_logon_and_off_removes_it() {
    let runner = autostart(Os::Linux, Entry::Runner(Some("box".into())));
    let plan = autostart_on(&runner);
    let (path, unit) = written(&plan).pop().unwrap();
    assert_eq!(
        path,
        PathBuf::from("/home/alex/.config/systemd/user/al-localrunner-runner-box.service")
    );
    assert!(
        unit.contains("\"runner\" \"run\" \"--name\" \"box\" \"--background\""),
        "{unit}"
    );
    assert!(
        !unit.contains("UMask"),
        "a user's own processes keep the user's umask: {unit}"
    );
    assert!(
        runs(&plan).contains(&"systemctl --user enable al-localrunner-runner-box.service".into())
    );
    assert!(autostart_off(&runner).contains(&Action::RemoveFile(path)));

    let mac = autostart(Os::MacOs, Entry::Runner(None));
    let plan = autostart_on(&mac);
    let (path, agent) = written(&plan).pop().unwrap();
    assert_eq!(
        path,
        PathBuf::from("/home/alex/Library/LaunchAgents/com.al-localrunner.runner.plist")
    );
    assert!(agent.contains("<string>runner</string>") && !agent.contains("UserName"));
    assert!(!agent.contains("Umask"), "{agent}");
    assert!(agent.contains("<string>/home/alex/state &amp; more</string>"));
    assert!(runs(&plan)
        .iter()
        .any(|r| r.starts_with("launchctl bootstrap gui/1000")));
}

#[test]
fn installing_user_is_added_to_local_users_once() {
    let empty = ensure_local_user("", "alex").unwrap().unwrap();
    let file = lr_broker::policy::load(&empty).unwrap();
    assert_eq!(file.local_users.len(), 1);
    assert_eq!(file.local_users[0].name, "alex");
    assert_eq!(ensure_local_user(&empty, "alex").unwrap(), None);
    let two = ensure_local_user(&empty, "ci-agent").unwrap().unwrap();
    assert_eq!(lr_broker::policy::load(&two).unwrap().local_users.len(), 2);
}

#[test]
fn autostart_on_linux_hints_at_enable_linger_and_nowhere_else() {
    use lr_cli::commands::service_cmd::linger_hint;
    assert_eq!(
        linger_hint(Os::Linux, true, false),
        Some("to start without logging in: loginctl enable-linger")
    );
    assert_eq!(linger_hint(Os::Linux, false, false), None);
    assert_eq!(linger_hint(Os::Linux, true, true), None);
    assert_eq!(linger_hint(Os::Windows, true, false), None);
    assert_eq!(linger_hint(Os::MacOs, true, false), None);
}

fn runner_service(os: Os, name: &str) -> RunnerServiceInputs {
    RunnerServiceInputs {
        os,
        exe: PathBuf::from("/home/alex/.local/bin/localrunner"),
        name: name.into(),
        state_dir: PathBuf::from("/home/alex/state & more"),
        config_dir: None,
        user: "alex".into(),
        secret_files: Vec::new(),
        granted_files: Vec::new(),
    }
}

fn root_like(text: &str) -> bool {
    text.contains("User=root")
        || text.contains("<string>root</string>")
        || text.contains("LocalSystem")
        || text.contains(r"NT AUTHORITY\SYSTEM")
        || text.contains("obj= SYSTEM")
}

#[test]
fn broker_service_and_login_autostart_never_create_a_runner_service_and_the_runner_service_is_never_root(
) {
    for os in ALL {
        let service = format!("{:?}", install_service(&inputs(os)));
        assert!(
            !service.contains("runner run") && !service.contains("\"runner\""),
            "{os:?}: broker install-service installs only the broker"
        );
        let runner = format!("{:?}", runner_service::install(&runner_service(os, "box")));
        assert!(!root_like(&runner), "{os:?}: {runner}");
        for entry in [Entry::Runner(None), Entry::Runner(Some("gpu".into()))] {
            let plan = autostart_on(&autostart(os, entry));
            for r in runs(&plan) {
                let system_wide = r.starts_with("sc.exe")
                    || r.contains("New-Service")
                    || (r.starts_with("systemctl") && !r.starts_with("systemctl --user"))
                    || r.contains("system/");
                assert!(
                    !system_wide,
                    "{os:?}: login autostart starts a runner as a service: {r}"
                );
            }
            for (path, _) in written(&plan) {
                let p = path.to_string_lossy().replace('\\', "/");
                assert!(
                    p.starts_with("/home/alex/"),
                    "{os:?}: the runner's entry is the user's own: {p}"
                );
            }
        }
    }
}

#[test]
fn updating_the_service_stops_it_copies_the_binary_and_starts_it_without_touching_the_registration()
{
    use lr_cli::os_service::plans::update_service;
    for os in [Os::Windows, Os::Linux, Os::MacOs] {
        let plan = update_service(
            os,
            Path::new("/new/localrunner"),
            Path::new("/svc/localrunner"),
        );
        let text: Vec<String> = plan.iter().map(|a| a.to_string()).collect();
        let steps = if os == Os::Windows { 3 } else { 6 };
        assert_eq!(plan.len(), steps, "{text:?}");
        let at = if os == Os::Windows { 1 } else { 2 };
        let placed = match (&plan[at], os) {
            (Action::Copy { from, to }, Os::Windows)
            | (Action::ReplaceBinary { from, to }, Os::Linux | Os::MacOs) => {
                from == Path::new("/new/localrunner") && to == Path::new("/svc/localrunner")
            }
            _ => false,
        };
        assert!(placed, "{os:?}: {text:?}");
        let all = text.join(
            "
",
        );
        assert!(!all.contains("create") && !all.contains("delete"), "{all}");
    }
}

#[test]
fn runner_service_runs_under_a_non_root_account_on_every_os() {
    for os in ALL {
        let i = runner_service(os, "box");
        assert_eq!(runner_service::check_identity(&i), Ok(()), "{os:?}");
        let plan = runner_service::install(&i);
        let runs = runs(&plan);
        match os {
            Os::Windows => {
                assert_eq!(runner_service::service_name(os, "box"), "AlLocalRunner-box");
                assert_eq!(runner_service::account(&i), r"NT SERVICE\AlLocalRunner-box");
                let create = runs
                    .iter()
                    .find(|r| r.starts_with("sc.exe create AlLocalRunner-box "))
                    .unwrap();
                assert!(
                    create.contains(r"obj= NT SERVICE\AlLocalRunner-box"),
                    "{create}"
                );
                assert!(create.contains("start= demand"), "{create}");
                assert!(
                    runs.contains(
                        &"sc.exe privs AlLocalRunner-box SeChangeNotifyPrivilege/SeCreateGlobalPrivilege"
                            .to_string()
                    ),
                    "the service token keeps no impersonation privilege: {runs:?}"
                );
                assert!(runs.contains(
                    &"sc.exe failure AlLocalRunner-box reset= 86400 actions= restart/5000"
                        .to_string()
                ));
                let auto = config_auto(&runs);
                let start = runs
                    .iter()
                    .position(|r| r == "sc.exe start AlLocalRunner-box")
                    .unwrap();
                let grant = runs.iter().position(|r| r.starts_with("icacls")).unwrap();
                assert!(grant < auto && auto < start, "{runs:?}");
            }
            Os::Linux => {
                let (path, unit) = written(&plan).pop().unwrap();
                assert_eq!(
                    path,
                    PathBuf::from("/etc/systemd/system/al-localrunner-runner-box.service")
                );
                assert!(unit.contains("\nUser=alex\n"), "{unit}");
                assert!(unit.contains("\nNoNewPrivileges=true\n"), "{unit}");
                assert!(
                    unit.contains("\nDelegate=yes\n\n[Install]\n"),
                    "jobs of `limit` need a cgroup subtree of their own: {unit}"
                );
                assert!(unit.contains("\nRestart=on-failure\n"), "{unit}");
                assert!(unit.contains("WantedBy=multi-user.target"), "{unit}");
                assert_eq!(
                    runs,
                    vec![
                        "systemctl daemon-reload".to_string(),
                        "systemctl enable --now al-localrunner-runner-box.service".to_string()
                    ]
                );
            }
            Os::MacOs => {
                let (path, daemon) = written(&plan).pop().unwrap();
                assert_eq!(
                    path,
                    PathBuf::from("/Library/LaunchDaemons/com.al-localrunner.runner-box.plist")
                );
                assert!(
                    daemon.contains("<key>UserName</key>\n  <string>alex</string>"),
                    "{daemon}"
                );
                assert!(
                    daemon.contains(
                        "<key>KeepAlive</key>\n  <dict>\n    <key>SuccessfulExit</key>\n    <false/>\n  </dict>"
                    ),
                    "a runner stopped by `down` stays stopped: {daemon}"
                );
                assert!(runs.contains(&format!("launchctl bootstrap system {}", path.display())));
            }
        }
        for root in ["root", "SYSTEM", r"NT AUTHORITY\SYSTEM", "LocalSystem"] {
            let refused = runner_service::check_identity(&RunnerServiceInputs {
                user: root.into(),
                ..runner_service(os, "box")
            })
            .unwrap_err();
            assert!(refused.contains(root), "{os:?}: {refused}");
        }
    }
}

#[test]
fn runner_service_plan_names_the_runner_and_state_dir() {
    for os in ALL {
        let mut i = runner_service(os, "box");
        i.config_dir = Some(PathBuf::from("/home/alex/config"));
        let plan = runner_service::install(&i);
        let args = runner_service::run_args(&i);
        assert_eq!(args[0], "/home/alex/.local/bin/localrunner");
        let words = args[1..].join(" ");
        assert!(
            words.starts_with("runner run --name box --service"),
            "{os:?}: {words}"
        );
        assert!(
            words.contains("--state-dir /home/alex/state & more --config-dir /home/alex/config"),
            "{os:?}: {words}"
        );
        assert_eq!(
            words.contains("--owner alex"),
            os == Os::Windows,
            "{os:?}: only the Windows service account differs from the installing user: {words}"
        );
        match os {
            Os::Windows => {
                let runs = runs(&plan);
                let create = runs
                    .iter()
                    .find(|r| r.starts_with("sc.exe create"))
                    .unwrap();
                let job_root = runner_service::job_root(&i).unwrap();
                assert!(
                    create.contains(r#"runner run --name box --service --owner alex --job-root"#)
                        && create.contains(&job_root.display().to_string())
                        && create.contains(r#"--state-dir "/home/alex/state & more""#),
                    "{create}"
                );
                let state = Path::new("/home/alex/state & more");
                for (path, rights) in [
                    (state.join("runner").join("box"), "(OI)(CI)M"),
                    (state.join("disk-reservations"), "(OI)(CI)M"),
                    (state.join("machine-id"), "(R)"),
                    (PathBuf::from("/home/alex/config"), "(OI)(CI)RX"),
                    (PathBuf::from("/home/alex/.local/bin"), "(OI)(CI)RX"),
                ] {
                    let grant = format!(
                        r"icacls {} /grant NT SERVICE\AlLocalRunner-box:{rights}",
                        path.display()
                    );
                    assert!(runs.contains(&grant), "{grant} missing in {runs:?}");
                }
                let on_root = format!("icacls {} /grant", state.display());
                assert!(
                    !runs.iter().any(|r| r.starts_with(&format!("{on_root} "))),
                    "no right on the whole state directory: {runs:?}"
                );
                assert!(
                    !runs
                        .iter()
                        .any(|r| r.contains("runner.toml") || r.contains("logging.toml")),
                    "a separate configuration directory is read as a whole: {runs:?}"
                );
            }
            Os::Linux => {
                let (_, unit) = written(&plan).pop().unwrap();
                assert!(
                    unit.contains(
                        "ExecStart=\"/home/alex/.local/bin/localrunner\" \"runner\" \"run\" \"--name\" \"box\" \"--service\" \"--state-dir\" \"/home/alex/state & more\""
                    ),
                    "{unit}"
                );
            }
            Os::MacOs => {
                let (_, daemon) = written(&plan).pop().unwrap();
                assert!(daemon.contains("<string>box</string>"), "{daemon}");
                assert!(
                    daemon.contains("<string>/home/alex/state &amp; more</string>"),
                    "{daemon}"
                );
            }
        }
    }
}

#[test]
fn a_windows_runner_service_gets_its_own_directory_and_not_the_state_of_others() {
    let i = runner_service(Os::Windows, "box");
    let state = i.state_dir.clone();
    let install = runner_service::install(&i);
    let uninstall = runner_service::uninstall(&i, false);
    let grants: Vec<String> = runs(&install)
        .into_iter()
        .filter(|r| r.starts_with("icacls") && r.contains(" /grant "))
        .collect();
    for (path, rights) in [
        (state.join("runner").join("box"), "(OI)(CI)M"),
        (runner_service::job_root(&i).unwrap(), "(OI)(CI)M"),
        (state.join("disk-reservations"), "(OI)(CI)M"),
        (state.join("machine-id"), "(R)"),
        (state.join("runner.toml"), "(R)"),
        (state.join("logging.toml"), "(R)"),
        (PathBuf::from("/home/alex/.local/bin"), "(OI)(CI)RX"),
    ] {
        let grant = format!(
            r"icacls {} /grant NT SERVICE\AlLocalRunner-box:{rights}",
            path.display()
        );
        assert!(grants.contains(&grant), "{grant} missing in {grants:?}");
        let revoke = format!(
            r"icacls {} /remove NT SERVICE\AlLocalRunner-box",
            path.display()
        );
        assert!(runs(&uninstall).contains(&revoke), "{revoke} missing");
    }
    assert_eq!(grants.len(), 7, "{grants:?}");
    for kept in [
        "broker.db",
        "hub.db",
        "policy.toml",
        "participant.key",
        "logs",
    ] {
        assert!(
            !grants
                .iter()
                .any(|g| g.contains(kept) && !g.contains("box")),
            "{kept}: {grants:?}"
        );
    }
    assert!(
        install.contains(&Action::CreateDir(state.join("disk-reservations"))),
        "{install:?}"
    );
    let note = runner_service::network_identity_note(&i);
    assert!(
        note.contains(r"NT SERVICE\AlLocalRunner-box") && note.contains(r"DOMAIN\HOST$"),
        "{note}"
    );
    for a in install.iter().chain(uninstall.iter()) {
        if let Action::Run { args, tolerate, .. } = a {
            let optional = args
                .first()
                .is_some_and(|p| p.ends_with("runner.toml") || p.ends_with("logging.toml"));
            let jobs =
                args.iter().any(|w| w == "/remove") && args[0].contains("Al.LocalRunner.Jobs");
            if jobs {
                assert_eq!(tolerate, &Tolerate::Codes(vec![2, 3]), "{a}");
                continue;
            }
            if args.iter().any(|w| w == "/grant" || w == "/remove")
                && !args[0].ends_with("participant.key")
            {
                assert_eq!(
                    tolerate == &Tolerate::Anything,
                    optional,
                    "only a configuration file may be missing: {a}"
                );
            }
        }
    }
}

#[test]
fn runner_service_off_removes_only_that_runner() {
    for os in ALL {
        let plan = runner_service::uninstall(&runner_service(os, "box"), false);
        let text: Vec<String> = plan.iter().map(|a| a.to_string()).collect();
        let all = text.join("\n");
        assert!(!all.contains("Broker") && !all.contains("broker"), "{all}");
        assert!(
            !plan.iter().any(|a| matches!(a, Action::RemoveDirAll(_))),
            "{os:?}: the runner's state stays"
        );
        for a in &plan {
            if let Action::Run {
                tolerate, program, ..
            } = a
            {
                let optional = a.to_string().contains("runner.toml")
                    || a.to_string().contains("logging.toml")
                    || a.to_string().contains("Al.LocalRunner.Jobs");
                assert_eq!(
                    tolerate == &Tolerate::Nothing,
                    program == "icacls" && !optional,
                    "{os:?}: a right that is not taken back is reported, the rest is tolerated: {a}"
                );
            }
        }
        let runs = runs(&plan);
        match os {
            Os::Windows => {
                let stop = runs
                    .iter()
                    .position(|r| r == "sc.exe stop AlLocalRunner-box")
                    .unwrap();
                let revoke = runs
                    .iter()
                    .position(|r| r.starts_with("icacls") && r.contains("/remove"))
                    .unwrap();
                let delete = runs
                    .iter()
                    .position(|r| r == "sc.exe delete AlLocalRunner-box")
                    .unwrap();
                assert!(
                    stop < revoke && revoke < delete,
                    "the account is named while it still exists: {runs:?}"
                );
            }
            Os::Linux => {
                assert!(runs
                    .contains(&"systemctl disable --now al-localrunner-runner-box.service".into()));
                assert!(plan.contains(&Action::RemoveFile(PathBuf::from(
                    "/etc/systemd/system/al-localrunner-runner-box.service"
                ))));
            }
            Os::MacOs => {
                assert!(
                    runs.contains(&"launchctl bootout system/com.al-localrunner.runner-box".into())
                );
                assert!(plan.contains(&Action::RemoveFile(PathBuf::from(
                    "/Library/LaunchDaemons/com.al-localrunner.runner-box.plist"
                ))));
            }
        }
        let other = format!(
            "{:?}",
            runner_service::uninstall(&runner_service(os, "gpu"), true)
        );
        assert!(!other.contains("box"), "{os:?}: {other}");
    }
}

fn key_of(i: &RunnerServiceInputs) -> String {
    i.state_dir
        .join("runner")
        .join(&i.name)
        .join("participant.key")
        .display()
        .to_string()
}

fn config_auto(runs: &[String]) -> usize {
    let configs: Vec<usize> = runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.starts_with("sc.exe config AlLocalRunner-box "))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(
        configs.len(),
        1,
        "one `sc config` at the end changes an existing service, after the risky steps: {runs:#?}"
    );
    let line = &runs[configs[0]];
    assert!(
        line.contains("start= auto")
            && line.contains("binPath=")
            && line.contains(r"obj= NT SERVICE\AlLocalRunner-box"),
        "{line}"
    );
    configs[0]
}

fn at(runs: &[String], line: &str) -> usize {
    runs.iter()
        .position(|r| r == line)
        .unwrap_or_else(|| panic!("{line} missing in {runs:#?}"))
}

#[test]
fn windows_runner_service_hands_the_runner_key_to_the_service_account_before_it_starts() {
    let i = runner_service(Os::Windows, "box");
    let plan = runner_service::install(&i);
    let runs = runs(&plan);
    let key = key_of(&i);
    let create = runs
        .iter()
        .position(|r| r.starts_with("sc.exe create"))
        .unwrap();
    let take = at(&runs, &format!("takeown /F {key} /A"));
    let grant = at(
        &runs,
        &format!(r"icacls {key} /inheritance:r /grant:r NT SERVICE\AlLocalRunner-box:(F)"),
    );
    let user_out = at(&runs, &format!("icacls {key} /remove alex"));
    let auto = config_auto(&runs);
    let start = at(&runs, "sc.exe start AlLocalRunner-box");
    let privs = at(
        &runs,
        "sc.exe privs AlLocalRunner-box SeChangeNotifyPrivilege/SeCreateGlobalPrivilege",
    );
    let failure = at(&runs, "sc.exe failureflag AlLocalRunner-box 1");
    let dirs = runs
        .iter()
        .position(|r| r.starts_with("icacls") && r.contains("(OI)(CI)"))
        .unwrap();
    assert!(
        create < dirs
            && dirs < take
            && take < grant
            && grant < user_out
            && user_out < privs
            && privs < failure
            && failure < auto
            && auto < start,
        "the administrators take the key first, so a re-run over a service that already holds \
         it works; the key is the account's alone before the start: {runs:#?}"
    );
    assert!(
        !runs
            .iter()
            .any(|r| r.contains("/setowner") && r.contains(&key)),
        "the administrators stay the owner, which the key check accepts; no step needs the \
         restore privilege: {runs:#?}"
    );
    assert_key_steps_are_checked(&plan, &key);
    for os in [Os::Linux, Os::MacOs] {
        let text = format!("{:?}", runner_service::install(&runner_service(os, "box")));
        assert!(
            !text.contains("participant.key"),
            "{os:?}: the user's key stays the user's"
        );
    }
}

#[test]
fn windows_runner_service_off_gives_the_key_back_while_the_account_still_exists() {
    let i = runner_service(Os::Windows, "box");
    let plan = runner_service::uninstall(&i, true);
    let runs = runs(&plan);
    let key = key_of(&i);
    let stop = at(&runs, "sc.exe stop AlLocalRunner-box");
    let take = at(&runs, &format!("takeown /F {key} /A"));
    let grant = at(
        &runs,
        &format!("icacls {key} /inheritance:r /grant:r alex:(F)"),
    );
    let service_out = at(
        &runs,
        &format!(r"icacls {key} /remove NT SERVICE\AlLocalRunner-box"),
    );
    let delete = at(&runs, "sc.exe delete AlLocalRunner-box");
    assert!(
        stop < take && take < grant && grant < service_out && service_out < delete,
        "{runs:#?}"
    );
    assert!(!runs.iter().any(|r| r.contains("/setowner")), "{runs:#?}");
    assert_key_steps_are_checked(&plan, &key);
    let kept = format!("{:?}", runner_service::uninstall(&i, false));
    assert!(
        !kept.contains("participant.key"),
        "no key to give back: {kept}"
    );
}

fn assert_key_steps_are_checked(plan: &[Action], key: &str) {
    let steps: Vec<&Action> = plan
        .iter()
        .filter(|a| matches!(a, Action::Run { args, .. } if args.iter().any(|w| w == key)))
        .collect();
    assert_eq!(steps.len(), 3, "{steps:#?}");
    for a in steps {
        assert!(
            matches!(
                a,
                Action::Run {
                    tolerate: Tolerate::Nothing,
                    ..
                }
            ),
            "a failed key step must stop the plan, not pass as success: {a}"
        );
    }
}

const ALEX: &str = "S-1-5-21-1-1001";
const SERVICE: &str = "S-1-5-80-1";
const ADMINS: &str = "S-1-5-32-544";

fn read(owner: &str, allowed: &[&str]) -> runner_service::KeyState {
    runner_service::KeyState::Read(runner_service::KeyAccess {
        owner: Some(owner.into()),
        allowed: Some(allowed.iter().map(|s| s.to_string()).collect()),
    })
}

#[test]
fn the_key_goes_to_the_service_only_from_its_owner_or_back_to_the_service_owner() {
    use runner_service::{key_handover_refusal, restore_owner, KeyState};
    let refusal = |user: &str, id: &str, key: &KeyState, service: Option<Option<String>>| {
        key_handover_refusal(
            "box",
            user,
            Some(id),
            Some(SERVICE),
            Path::new(r"C:\s\runner\box\participant.key"),
            key,
            service,
        )
    };
    assert_eq!(refusal("PC\\alex", ALEX, &read(ALEX, &[ALEX]), None), None);
    assert_eq!(
        refusal("PC\\alex", ALEX, &read(ADMINS, &[ALEX]), None),
        None,
        "a key written from an elevated shell, or given back by off, is still alex's"
    );
    let bob = refusal("PC\\bob", "S-1-5-21-1-1002", &read(ALEX, &[ALEX]), None).unwrap();
    assert!(
        bob.contains("PC\\bob") && bob.contains(ALEX) && bob.contains("runner box"),
        "{bob}"
    );
    assert_eq!(
        refusal(
            "PC\\alex",
            ALEX,
            &read(ADMINS, &[SERVICE]),
            Some(Some("PC\\alex".into()))
        ),
        None,
        "a re-run over alex's own service, which holds the key"
    );
    assert_eq!(
        refusal(
            "PC\\alex",
            ALEX,
            &KeyState::Unreadable,
            Some(Some("PC\\alex".into()))
        ),
        None,
        "a re-run over a key an older version handed over with the account as its owner"
    );
    for service in [None, Some(None), Some(Some("PC\\bob".into()))] {
        let left = refusal("PC\\alex", ALEX, &read(ADMINS, &[SERVICE]), service.clone()).unwrap();
        assert!(
            left.contains("takeown /F") && left.contains("PC\\alex:(F)"),
            "a key left with the service account names the commands that give it back: {service:?}: {left}"
        );
        let e = refusal("PC\\alex", ALEX, &KeyState::Unreadable, service.clone()).unwrap();
        assert!(e.contains("cannot read"), "{service:?}: {e}");
    }
    let missing = refusal("PC\\alex", ALEX, &KeyState::Missing, None).unwrap();
    assert!(missing.contains("runner join"), "{missing}");

    let key = Path::new(r"C:\Users\alex\state\runner\box\participant.key");
    assert_eq!(
        restore_owner("box", key, false, Some(Some("PC\\alex".into()))),
        Ok(None)
    );
    assert_eq!(
        restore_owner("box", key, true, None),
        Ok(None),
        "no service, nothing to give back"
    );
    assert_eq!(
        restore_owner("box", key, true, Some(Some("PC\\alex".into()))),
        Ok(Some("PC\\alex".into())),
        "the key goes back to the user the service was installed for, not to whoever runs off"
    );
    let unknown = restore_owner("box", key, true, Some(None)).unwrap_err();
    assert!(
        unknown.contains("takeown /F") && unknown.contains("<user>"),
        "{unknown}"
    );
}

#[test]
fn the_service_owner_is_read_from_the_service_command_line() {
    use runner_service::owner_from_command_line;
    assert_eq!(
        owner_from_command_line(
            r"C:\bin\localrunner.exe runner run --name box --service --owner PC\alex --state-dir C:\s"
        ),
        Some("PC\\alex".into())
    );
    assert_eq!(
        owner_from_command_line(
            r#""C:\Program Files\lr.exe" runner run --name box --service --owner "PC\alex smith" --state-dir "C:\my state""#
        ),
        Some("PC\\alex smith".into())
    );
    assert_eq!(
        owner_from_command_line(
            r#""C:\Users\Алексей\lr.exe" runner run --name box --service --owner "ПК\Алексей Петров" --state-dir "C:\Users\Алексей\state""#
        ),
        Some("ПК\\Алексей Петров".into()),
        "the service configuration is read as UTF-16, so a Cyrillic account survives"
    );
    assert_eq!(
        owner_from_command_line(r"C:\bin\localrunner.exe runner run --name box --service"),
        None
    );
}

#[test]
fn the_key_given_back_is_checked_and_a_failure_prints_the_manual_command() {
    use runner_service::{key_recovery, restore_verdict, KeyState};
    let key = Path::new(r"C:\s\runner\box\participant.key");
    let command = key_recovery(key, "PC\\alex", r"NT SERVICE\AlLocalRunner-box");
    assert_eq!(
        command,
        concat!(
            "\n  takeown /F \"C:\\s\\runner\\box\\participant.key\" /A",
            "\n  icacls \"C:\\s\\runner\\box\\participant.key\" /inheritance:r /grant:r \"PC\\alex:(F)\"",
            "\n  icacls \"C:\\s\\runner\\box\\participant.key\" /remove \"NT SERVICE\\AlLocalRunner-box\"",
        ),
        "one command per line: they work in cmd and in PowerShell alike"
    );
    let verdict = |state: &KeyState| {
        restore_verdict(
            "box",
            key,
            state,
            "PC\\alex",
            Some(ALEX),
            r"NT SERVICE\AlLocalRunner-box",
        )
    };
    assert_eq!(verdict(&read(ALEX, &[ALEX])), Ok(None));
    assert_eq!(verdict(&read(ADMINS, &[ALEX])), Ok(None));
    for wrong in [
        read(SERVICE, &[SERVICE]),
        read(ADMINS, &[SERVICE]),
        read(ALEX, &[ALEX, SERVICE]),
        read(ALEX, &[]),
        read("S-1-5-21-1-1002", &[ALEX]),
    ] {
        let e = verdict(&wrong).unwrap_err();
        assert!(e.contains("runner box") && e.ends_with(&command), "{e}");
    }
    let note = verdict(&KeyState::Unreadable).unwrap().unwrap();
    assert!(
        note.contains("icacls") && note.contains("PC\\alex"),
        "{note}"
    );
}

#[test]
fn the_key_handed_to_the_service_is_checked_and_a_failure_prints_the_manual_command() {
    use runner_service::{handover_verdict, KeyState};
    let key = Path::new(r"C:\s\runner\box\participant.key");
    let verdict = |state: &KeyState| {
        handover_verdict(
            "box",
            key,
            state,
            r"NT SERVICE\AlLocalRunner-box",
            Some(SERVICE),
            "PC\\alex",
            "run-off-box",
        )
    };
    assert_eq!(verdict(&read(ADMINS, &[SERVICE])), Ok(()));
    assert_eq!(verdict(&read(SERVICE, &[SERVICE])), Ok(()));
    for wrong in [
        read(ADMINS, &[SERVICE, ALEX]),
        read(ALEX, &[SERVICE]),
        read(ADMINS, &[ALEX]),
        KeyState::Unreadable,
    ] {
        let e = verdict(&wrong).unwrap_err();
        assert!(
            e.contains("runner box")
                && e.contains("takeown /F")
                && e.contains("PC\\alex:(F)")
                && e.ends_with("then run: run-off-box"),
            "{e}"
        );
    }
}

#[derive(Default)]
struct FailOn {
    fail_on: Vec<&'static str>,
    fail_second: Vec<&'static str>,
    exists: bool,
    applied: RefCell<Vec<String>>,
}

impl System for FailOn {
    fn apply(&self, action: &Action) -> Result<(), String> {
        let line = match action {
            Action::Run { program, args, .. } => format!("{program} {}", args.join(" ")),
            other => other.to_string(),
        };
        let earlier = self
            .applied
            .borrow()
            .iter()
            .filter(|l| self.fail_second.iter().any(|f| l.contains(f)))
            .count();
        self.applied.borrow_mut().push(line.clone());
        let tolerate = match action {
            Action::Run { tolerate, .. } => tolerate.clone(),
            _ => Tolerate::Nothing,
        };
        if self.exists && line.starts_with("sc.exe create") {
            return match tolerate {
                Tolerate::Nothing => Err("exit code 1073: the service exists".into()),
                _ => Ok(()),
            };
        }
        let fails = self.fail_on.iter().any(|f| line.contains(f))
            || (earlier == 1 && self.fail_second.iter().any(|f| line.contains(f)));
        match fails && tolerate != Tolerate::Anything {
            true => Err("exit code 5: denied".into()),
            false => Ok(()),
        }
    }
}

fn install_probed(system: &FailOn, i: &RunnerServiceInputs, existed: bool) -> Result<(), String> {
    let ours = runner_service::service_config_for(i);
    runner_service::apply_install(
        system,
        i,
        existed,
        &mut || Some(Some(ours.clone())),
        &mut || true,
    )
}

fn fail_on(steps: &[&'static str]) -> FailOn {
    FailOn {
        fail_on: steps.to_vec(),
        ..FailOn::default()
    }
}

#[test]
fn a_failed_first_install_is_undone_and_gives_the_key_back() {
    let i = runner_service(Os::Windows, "box");
    let key = key_of(&i);
    let system = fail_on(&["sc.exe start"]);
    let e = install_probed(&system, &i, false).unwrap_err();
    let applied = system.applied.borrow().join("\n");
    assert!(
        applied.contains(&format!("icacls {key} /inheritance:r /grant:r alex:(F)"))
            && applied.contains("sc.exe delete AlLocalRunner-box"),
        "{applied}"
    );
    assert!(e.contains("undone"), "{e}");
}

#[test]
fn a_first_install_that_failed_before_the_key_steps_leaves_the_key_alone() {
    let i = runner_service(Os::Windows, "box");
    let system = fail_on(&["(OI)(CI)M"]);
    let e = install_probed(&system, &i, false).unwrap_err();
    let applied = system.applied.borrow().join("\n");
    assert!(!applied.contains("takeown"), "{applied}");
    assert!(
        applied.contains("sc.exe delete AlLocalRunner-box"),
        "{applied}"
    );
    assert!(e.contains("undone"), "{e}");
}

#[test]
fn a_re_run_that_failed_before_its_config_leaves_the_service_definition_as_it_was() {
    let i = runner_service(Os::Windows, "box");
    for step in ["(OI)(CI)M", "takeown", "sc.exe privs", "sc.exe failure "] {
        let system = fail_on(&[step]);
        let e = install_probed(&system, &i, true).unwrap_err();
        let applied = system.applied.borrow().join("\n");
        assert!(
            !applied.contains("sc.exe delete")
                && !applied.contains("sc.exe stop")
                && !applied.contains("sc.exe config"),
            "{step}: {applied}"
        );
        assert!(
            e.contains("existed before") && e.contains("definition was not changed"),
            "{step}: {e}"
        );
        assert!(!e.contains("undone"), "{step}: {e}");
    }
}

#[test]
fn a_re_run_that_failed_at_the_start_says_the_definition_was_updated() {
    let i = runner_service(Os::Windows, "box");
    let system = fail_on(&["sc.exe start"]);
    let e = install_probed(&system, &i, true).unwrap_err();
    let applied = system.applied.borrow().join("\n");
    assert!(
        !applied.contains("sc.exe delete") && !applied.contains("sc.exe stop"),
        "{applied}"
    );
    assert!(
        e.contains("existed before")
            && e.contains("definition was updated")
            && !e.contains("left as it was")
            && !e.contains("undone"),
        "{e}"
    );
}

#[test]
fn a_service_created_by_someone_else_after_the_check_is_never_undone() {
    let i = runner_service(Os::Windows, "box");
    let system = FailOn {
        exists: true,
        fail_on: vec!["sc.exe start"],
        ..FailOn::default()
    };
    let e = install_probed(&system, &i, false).unwrap_err();
    let applied = system.applied.borrow().join("\n");
    assert!(
        !applied.contains("sc.exe delete") && !applied.contains("sc.exe stop"),
        "sc create answered 1073: the service is not this run's: {applied}"
    );
    assert!(e.contains("existed before"), "{e}");
    let ok = FailOn {
        exists: true,
        ..FailOn::default()
    };
    assert_eq!(install_probed(&ok, &i, false), Ok(()));
}

#[test]
fn an_undo_stops_at_a_failed_key_step_and_never_deletes_the_service_after_it() {
    let i = runner_service(Os::Windows, "box");
    let key = key_of(&i);
    let system = FailOn {
        fail_on: vec!["sc.exe start"],
        fail_second: vec!["takeown"],
        ..FailOn::default()
    };
    let e = install_probed(&system, &i, false).unwrap_err();
    let applied = system.applied.borrow();
    let handed = applied
        .iter()
        .position(|l| l == &format!("icacls {key} /remove alex"))
        .expect("the install handed the key over");
    let undo_take = applied
        .iter()
        .rposition(|l| l.starts_with("takeown"))
        .unwrap();
    assert!(handed < undo_take, "{applied:#?}");
    assert!(
        !applied.iter().any(|l| l.contains("sc.exe delete")),
        "the service stays until the key is back: {applied:#?}"
    );
    assert!(
        e.contains("takeown /F") && e.contains(&runner_service::off_command(&i)),
        "{e}"
    );
    assert!(!e.contains("undone"), "{e}");
}

#[test]
fn off_waits_for_the_service_to_stop_before_it_touches_the_key() {
    let i = runner_service(Os::Windows, "box");
    let system = FailOn::default();
    let e = runner_service::apply_uninstall(&system, &i, true, &mut || false).unwrap_err();
    let applied = system.applied.borrow().join("\n");
    assert_eq!(applied, "sc.exe stop AlLocalRunner-box", "{applied}");
    assert!(
        e.contains("did not stop") && e.contains("Stop-Service AlLocalRunner-box"),
        "{e}"
    );
    let system = FailOn::default();
    assert_eq!(
        runner_service::apply_uninstall(&system, &i, true, &mut || true),
        Ok(())
    );
    assert!(system
        .applied
        .borrow()
        .iter()
        .any(|l| l == "sc.exe delete AlLocalRunner-box"));
}

#[test]
fn off_reports_rights_it_could_not_take_back_and_still_removes_the_service() {
    let i = runner_service(Os::Windows, "box");
    let system = fail_on(&[r"/remove NT SERVICE\AlLocalRunner-box"]);
    let e = runner_service::apply_uninstall(&system, &i, false, &mut || true).unwrap_err();
    let applied = system.applied.borrow().join("\n");
    assert!(
        applied.contains("sc.exe delete AlLocalRunner-box"),
        "{applied}"
    );
    let state = Path::new("/home/alex/state & more")
        .join("runner")
        .join("box")
        .display()
        .to_string();
    assert!(
        e.contains("not taken back")
            && e.contains(&format!(
                r#"icacls "{state}" /remove "NT SERVICE\AlLocalRunner-box""#
            )),
        "{e}"
    );
    let key_fails = fail_on(&["takeown"]);
    let e = runner_service::apply_uninstall(&key_fails, &i, true, &mut || true).unwrap_err();
    assert!(
        !key_fails
            .applied
            .borrow()
            .iter()
            .any(|l| l.contains("sc.exe delete")),
        "a key not given back keeps the service: {e}"
    );
}

#[test]
fn the_service_is_confirmed_running_or_stopped_by_polling_a_probe() {
    use runner_service::confirm_state;
    let run = |states: &[Option<bool>], want: bool| {
        let mut left = states.iter().copied();
        let mut pauses = 0;
        let r = confirm_state(
            &mut || left.next().unwrap_or(Some(false)),
            &mut || pauses += 1,
            6,
            3,
            want,
        );
        (r, pauses)
    };
    assert_eq!(
        run(&[Some(false), Some(true), Some(true), Some(true)], true).0,
        Ok(())
    );
    assert_eq!(
        run(
            &[
                Some(true),
                Some(true),
                Some(false),
                Some(false),
                Some(false),
                Some(false)
            ],
            true
        ),
        (Err(Some(false)), 5),
        "a runner that starts and then stops (bad config, missing tool, key error) fails"
    );
    assert_eq!(run(&[None; 6], true).0, Err(None));
    assert_eq!(run(&[Some(false); 3], false).0, Ok(()));
    assert_eq!(run(&[Some(true); 6], false), (Err(Some(true)), 5));
}

#[test]
fn a_start_failure_names_the_log_and_the_state_command() {
    let line = runner_service::start_failure(
        Os::Windows,
        "box",
        Some(false),
        Path::new(r"C:\s\logs\service.log"),
    );
    assert!(
        line.contains("did not keep running")
            && line.contains(r"C:\s\logs\service.log")
            && line.contains("Get-Service AlLocalRunner-box"),
        "{line}"
    );
}

#[test]
fn the_service_command_line_is_split_with_windows_quoting() {
    use runner_service::{owner_from_command_line, split_command_line};
    assert_eq!(
        owner_from_command_line(
            r#""C:\Tools --owner ACME\alice\localrunner.exe" runner run --name box --service --owner PC\alex --state-dir C:\s"#
        ),
        Some(r"PC\alex".into())
    );
    assert_eq!(
        split_command_line(r#""C:\a b\lr.exe" x "y z" "q\"r" C:\d\ "e\\""#),
        vec![r"C:\a b\lr.exe", "x", "y z", "q\"r", r"C:\d\", r"e\",]
    );
    for (line, arg) in [
        (r#"p "a"b""#, "ab"),
        (r#"p a\"b"#, r#"a"b"#),
        (r#"p "a\\"b"#, r"a\b"),
        (r#"p a\\\"b"#, r#"a\"b"#),
        (r#"p a\b"#, r"a\b"),
        (r#"p a\\b"#, r"a\\b"),
        (r#"p "a\\\\" b"#, r"a\\"),
    ] {
        assert_eq!(
            split_command_line(line).get(1).map(String::as_str),
            Some(arg),
            "{line}"
        );
    }
}

#[test]
fn only_a_service_this_installation_registered_is_changed_or_removed() {
    use runner_service::{not_ours, service_config_for, ServiceConfig};
    let i = runner_service(Os::Windows, "box");
    let ours = service_config_for(&i);
    assert_eq!(not_ours("box", &ours, &i), None);
    let mut other_dir = i.clone();
    other_dir.state_dir = PathBuf::from(r"C:\other");
    let mut other_name = i.clone();
    other_name.name = "gpu".into();
    let mut other_exe = i.clone();
    other_exe.exe = PathBuf::from(r"C:\bin\something.exe");
    for (what, cfg) in [
        ("another state dir", service_config_for(&other_dir)),
        ("another runner", service_config_for(&other_name)),
        ("another program", service_config_for(&other_exe)),
        (
            "another account",
            ServiceConfig {
                account: "LocalSystem".into(),
                ..ours.clone()
            },
        ),
        (
            "not a runner service",
            ServiceConfig {
                command: r"C:\bin\localrunner.exe broker run --service".into(),
                ..ours.clone()
            },
        ),
    ] {
        let e = not_ours("box", &cfg, &i).unwrap_or_else(|| panic!("{what} passed"));
        assert!(
            e.contains("AlLocalRunner-box") && e.contains("not one this installation registered"),
            "{what}: {e}"
        );
    }
}

#[test]
fn a_failed_linux_install_names_the_command_that_cleans_up() {
    let i = runner_service(Os::Linux, "box");
    let system = fail_on(&["systemctl enable"]);
    let e = install_probed(&system, &i, false).unwrap_err();
    assert!(
        e.contains(&runner_service::off_command(&i))
            && e.contains("sudo '/home/alex/.local/bin/localrunner' '--state-dir'"),
        "{e}"
    );
}

#[test]
fn a_failed_windows_install_names_the_command_that_cleans_up() {
    let inputs = runner_service(Os::Windows, "box");
    let e = runner_service::install_failure(&inputs, "icacls ...: exit 5".into());
    assert!(
        e.starts_with("icacls ...: exit 5") && e.contains(&runner_service::off_command(&inputs)),
        "{e}"
    );
    assert!(
        e.contains("/home/alex/.local/bin/localrunner") && e.contains("--state-dir"),
        "the command names the binary and the installation: {e}"
    );
}

#[test]
fn root_is_refused_by_its_id_as_well_as_by_its_name() {
    for (user, id) in [("toor", "0"), ("svc", "S-1-5-18")] {
        let e = runner_service::identity_refusal(user, Some(id)).unwrap();
        assert!(e.contains(user), "{e}");
    }
    assert_eq!(runner_service::identity_refusal("alex", Some("1000")), None);
    assert!(runner_service::identity_refusal("root", None).is_some());
}

#[test]
fn a_directory_belongs_to_the_user_by_its_owner_id() {
    use runner_service::{dir_owned, KeyAccess, KeyState};
    let owned = |owner: &str| {
        KeyState::Read(KeyAccess {
            owner: Some(owner.into()),
            allowed: None,
        })
    };
    assert!(dir_owned(Os::Linux, &owned("1000"), Some("1000")));
    assert!(!dir_owned(Os::Linux, &owned("0"), Some("1000")));
    assert!(dir_owned(
        Os::Windows,
        &owned("S-1-5-21-1"),
        Some("S-1-5-21-1")
    ));
    assert!(dir_owned(
        Os::Windows,
        &owned("S-1-5-32-544"),
        Some("S-1-5-21-1")
    ));
    assert!(!dir_owned(
        Os::Windows,
        &owned("S-1-5-21-2"),
        Some("S-1-5-21-1")
    ));
    assert!(!dir_owned(
        Os::Windows,
        &KeyState::Unreadable,
        Some("S-1-5-21-1")
    ));
    assert!(!dir_owned(Os::Linux, &owned("1000"), None));
}

#[test]
fn a_login_autostart_is_refused_for_a_runner_that_is_an_os_service() {
    let e = runner_service::service_conflict(Os::Linux, "box", true).unwrap();
    assert!(
        e.contains("al-localrunner-runner-box")
            && e.contains("localrunner autostart off runner box --service"),
        "{e}"
    );
    assert_eq!(
        runner_service::service_conflict(Os::Linux, "box", false),
        None
    );
}

#[test]
fn a_local_ipc_runner_is_refused_a_windows_service_and_a_joined_one_is_not() {
    let refused = runner_service::local_runner_refusal(Os::Windows, "box", false).unwrap();
    assert!(
        [
            "broker add",
            "runner join",
            "autostart on runner box --service"
        ]
        .iter()
        .all(|c| refused.contains(c)),
        "{refused}"
    );
    assert_eq!(
        runner_service::local_runner_refusal(Os::Windows, "box", true),
        None
    );
    for os in [Os::Linux, Os::MacOs] {
        assert_eq!(
            runner_service::local_runner_refusal(os, "box", false),
            None,
            "{os:?}: the service runs as the user and reaches the user's broker"
        );
    }
}

#[test]
fn a_missing_foreign_or_login_started_runner_is_refused_a_service() {
    let missing = runner_service::runner_dir_refusal("box", false, true, "alex").unwrap();
    assert!(missing.contains("no runner box"), "{missing}");
    let foreign = runner_service::runner_dir_refusal("box", true, false, "alex").unwrap();
    assert!(
        foreign.contains("not owned by alex") && foreign.contains("--state-dir"),
        "{foreign}"
    );
    assert_eq!(
        runner_service::runner_dir_refusal("box", true, true, "alex"),
        None
    );
    let twice = runner_service::login_entry_refusal("box", true, "alex").unwrap();
    assert!(
        twice.contains("localrunner autostart off runner box") && twice.contains("alex"),
        "{twice}"
    );
    assert_eq!(
        runner_service::login_entry_refusal("box", false, "alex"),
        None
    );
}

#[test]
fn a_service_runner_the_user_cannot_reach_is_named_with_the_command_that_can() {
    let down = runner_service::unreachable_line(Os::Windows, "box", Some(true), "down");
    assert!(
        down.starts_with(
            "runner box runs as the OS service AlLocalRunner-box: down does not reach it"
        ),
        "{down}"
    );
    assert!(down.ends_with("Stop-Service AlLocalRunner-box"), "{down}");
    for what in ["reload", "upgrade"] {
        let line = runner_service::unreachable_line(Os::Windows, "box", None, what);
        assert!(
            line.ends_with("Restart-Service AlLocalRunner-box"),
            "{line}"
        );
        assert!(
            line.contains(&format!("{what} does not reach it")),
            "{line}"
        );
    }
    let linux = runner_service::unreachable_line(Os::Linux, "box", Some(true), "down");
    assert!(
        linux.ends_with("sudo systemctl stop al-localrunner-runner-box"),
        "{linux}"
    );
    let stopped = runner_service::unreachable_line(Os::Linux, "box", Some(false), "down");
    assert!(
        stopped.contains("is stopped")
            && stopped.ends_with("sudo systemctl restart al-localrunner-runner-box"),
        "{stopped}"
    );
}

#[test]
fn up_and_upgrade_leave_a_runner_service_to_its_manager_and_say_how_to_restart_it() {
    use lr_cli::commands::up_cmd::service_runner_line;
    assert_eq!(
        service_runner_line(Os::Windows, "box", Some(true)),
        "runner box: runs as the OS service AlLocalRunner-box"
    );
    for running in [Some(false), None] {
        let line = service_runner_line(Os::Linux, "box", running);
        assert!(
            line.contains("does not start a second copy")
                && line.ends_with("sudo systemctl restart al-localrunner-runner-box"),
            "{line}"
        );
    }
    let left = runner_service::upgrade_line(Os::MacOs, "box", true);
    assert!(
        left.contains("does not start it (--no-elevate)")
            && left.ends_with("sudo launchctl kickstart -k system/com.al-localrunner.runner-box"),
        "{left}"
    );
    let upgrade = runner_service::upgrade_line(Os::MacOs, "box", false);
    assert!(
        upgrade.contains("starts it again after the binary is replaced")
            && upgrade
                .ends_with("sudo launchctl kickstart -k system/com.al-localrunner.runner-box"),
        "{upgrade}"
    );
}

#[test]
fn graphics_and_ci_runners_are_refused_a_service() {
    let none: Vec<String> = Vec::new();
    let refused = runner_service::refusal("ci", &none).unwrap();
    assert!(refused.contains("`ci`"), "{refused}");
    for marker in [
        "emulator",
        "android-emulator",
        "gui",
        "ios_simulator",
        "graphics",
        "desktop",
        "display",
    ] {
        let refused = runner_service::refusal("box", &[marker.to_string()]).unwrap();
        assert!(refused.contains(marker), "{refused}");
    }
    for fine in ["cargo", "gradle", "guide", "linux", "docker"] {
        assert_eq!(
            runner_service::refusal("box", &[fine.to_string()]),
            None,
            "{fine}"
        );
    }
    assert_eq!(runner_service::refusal("ci-2", &none), None);
}

#[test]
fn a_service_that_appeared_during_install_is_used_only_when_it_is_ours() {
    let i = runner_service(Os::Windows, "box");
    let ours = runner_service::service_config_for(&i);
    let foreign = runner_service::ServiceConfig {
        account: "LocalSystem".into(),
        ..ours.clone()
    };
    for (what, config) in [
        ("foreign", Some(Some(foreign))),
        ("unreadable", Some(None)),
        ("gone again", None),
    ] {
        let system = FailOn {
            exists: true,
            ..FailOn::default()
        };
        let e =
            runner_service::apply_install(&system, &i, false, &mut || config.clone(), &mut || true)
                .unwrap_err();
        let applied = system.applied.borrow().clone();
        assert_eq!(
            applied.len(),
            1,
            "{what}: nothing after sc create runs: {applied:#?}"
        );
        assert!(
            e.contains("AlLocalRunner-box") && e.contains("left alone"),
            "{what}: {e}"
        );
    }
    let system = FailOn {
        exists: true,
        ..FailOn::default()
    };
    assert_eq!(
        runner_service::apply_install(
            &system,
            &i,
            false,
            &mut || Some(Some(ours.clone())),
            &mut || true
        ),
        Ok(())
    );
    assert!(system
        .applied
        .borrow()
        .iter()
        .any(|l| l.starts_with("sc.exe start")));
}

#[test]
fn a_rollback_waits_for_the_service_to_stop_before_it_touches_the_key() {
    let i = runner_service(Os::Windows, "box");
    let ours = runner_service::service_config_for(&i);
    let system = fail_on(&["sc.exe start"]);
    let mut asked = 0;
    let e = runner_service::apply_install(
        &system,
        &i,
        false,
        &mut || Some(Some(ours.clone())),
        &mut || {
            asked += 1;
            false
        },
    )
    .unwrap_err();
    assert_eq!(asked, 1);
    let applied = system.applied.borrow();
    let start = applied
        .iter()
        .position(|l| l.starts_with("sc.exe start"))
        .unwrap();
    assert_eq!(
        applied[start + 1..].to_vec(),
        vec!["sc.exe stop AlLocalRunner-box".to_string()],
        "a service still running keeps its key and stays: {applied:#?}"
    );
    assert!(
        e.contains("did not stop")
            && e.contains("Stop-Service AlLocalRunner-box")
            && e.contains(&runner_service::off_command(&i)),
        "{e}"
    );
}

#[test]
fn rights_not_taken_back_are_named_even_when_the_delete_fails() {
    let i = runner_service(Os::Windows, "box");
    let system = fail_on(&[r"/remove NT SERVICE\AlLocalRunner-box", "sc.exe delete"]);
    let e = runner_service::apply_uninstall(&system, &i, false, &mut || true).unwrap_err();
    let state = Path::new("/home/alex/state & more")
        .join("runner")
        .join("box")
        .display()
        .to_string();
    assert!(
        e.contains("sc.exe")
            && e.contains("delete")
            && e.contains(&format!(
                r#"icacls "{state}" /remove "NT SERVICE\AlLocalRunner-box""#
            )),
        "{e}"
    );
}

#[test]
fn the_program_of_a_service_is_compared_by_its_full_path() {
    use runner_service::{not_ours, service_config_for, ServiceConfig};
    let mut i = runner_service(Os::Windows, "box");
    i.exe = PathBuf::from(r"C:\Tools\LocalRunner\localrunner.exe");
    let ours = service_config_for(&i);
    for exe in [
        r"c:\tools\localrunner\LOCALRUNNER.EXE",
        "C:/Tools/LocalRunner/localrunner.exe",
    ] {
        let mut same = i.clone();
        same.exe = PathBuf::from(exe);
        assert_eq!(
            not_ours("box", &service_config_for(&same), &i),
            None,
            "{exe}"
        );
    }
    let (program, rest) = ours.command.split_once(' ').unwrap();
    assert!(!program.starts_with('"'), "{program}");
    let quoted = ServiceConfig {
        command: format!(r#""{program}" {rest}"#),
        ..ours.clone()
    };
    assert_eq!(not_ours("box", &quoted, &i), None, "{}", quoted.command);
    let unquoted = ServiceConfig {
        command: format!(r"C:\Tools\LocalRunner\localrunner.exe {rest}"),
        ..ours.clone()
    };
    assert!(!unquoted.command.starts_with('"'), "{}", unquoted.command);
    assert_eq!(not_ours("box", &unquoted, &i), None, "{}", unquoted.command);
    let state = i.state_dir.display().to_string();
    for encoded in ["/", r"\\"] {
        let with = ServiceConfig {
            command: ours
                .command
                .replace(&format!("{state}\""), &format!("{state}{encoded}\"")),
            ..ours.clone()
        };
        assert_ne!(with.command, ours.command, "{}", with.command);
        assert_eq!(not_ours("box", &with, &i), None, "{}", with.command);
    }
    let mut moved = i.clone();
    moved.exe = PathBuf::from(r"D:\other\localrunner.exe");
    let e = not_ours("box", &service_config_for(&moved), &i).expect("another directory");
    assert!(
        e.contains(r"D:\other\localrunner.exe")
            && e.contains(r"C:\Tools\LocalRunner\localrunner.exe")
            && e.contains("not one this installation registered"),
        "{e}"
    );
}

#[test]
fn a_windows_runner_service_works_in_a_job_root_only_it_and_the_administrators_write() {
    let i = runner_service(Os::Windows, "box");
    let root = runner_service::job_root(&i).unwrap();
    assert!(
        root.ends_with(Path::new("Al.LocalRunner.Jobs").join("box")),
        "{}",
        root.display()
    );
    assert!(
        !root.starts_with(&i.state_dir),
        "the job root is outside the closed state directory"
    );
    let dir = root.display().to_string();
    let install = runner_service::install(&i);
    let runs = runs(&install);
    let parent = lr_cli::paths::jobs_parent().display().to_string();
    let lines: Vec<String> = install
        .iter()
        .map(|a| match a {
            Action::CreateDir(p) => format!("mkdir {}", p.display()),
            Action::Run { program, args, .. } => format!("{program} {}", args.join(" ")),
            other => other.to_string(),
        })
        .collect();
    let at = |line: &str| {
        let found: Vec<usize> = (0..lines.len()).filter(|n| lines[*n] == line).collect();
        assert_eq!(found.len(), 1, "{line} in {lines:#?}");
        found[0]
    };
    let admins = "*S-1-5-32-544";
    let order = [
        at(&format!("mkdir {parent}")),
        at(&format!("check that {parent} is no link")),
        at(&format!("icacls {parent} /setowner {admins}")),
        at(&format!(
            "icacls {parent} /inheritance:r /grant:r {admins}:(OI)(CI)F *S-1-5-18:(OI)(CI)F *S-1-5-32-545:(RX)"
        )),
        at(&format!("mkdir {dir}")),
        at(&format!("check that {dir} is no link")),
        at(&format!("icacls {dir} /setowner {admins}")),
        at(&format!(
            "icacls {dir} /inheritance:r /grant:r {admins}:(OI)(CI)F *S-1-5-18:(OI)(CI)F alex:(OI)(CI)F"
        )),
        at(&format!(
            r"icacls {dir} /grant NT SERVICE\AlLocalRunner-box:(OI)(CI)M"
        )),
        lines.iter().position(|l| l.starts_with("sc.exe start")).unwrap(),
    ];
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "{order:?} {lines:#?}"
    );
    assert!(
        !runs
            .iter()
            .any(|r| r.contains("-545:(OI)") || r.contains("-545:(CI)")),
        "Users get no inherited right below the parent: {runs:?}"
    );
    assert!(
        !runs.iter().any(|r| r.contains(&dir) && r.contains("Users")),
        "no right for Users on the job root: {runs:?}"
    );
    let off = runs_of(&runner_service::uninstall(&i, false));
    let revoke = format!(r"icacls {dir} /remove NT SERVICE\AlLocalRunner-box");
    assert!(off.contains(&revoke), "{off:?}");
    assert!(
        !off.iter()
            .any(|r| r.contains("rmdir") || r.contains("del ")),
        "off keeps what jobs left: {off:?}"
    );
    for os in [Os::Linux, Os::MacOs] {
        let other = runner_service(os, "box");
        assert_eq!(runner_service::job_root(&other), None, "{os:?}");
        assert!(
            !runner_service::run_args(&other).contains(&"--job-root".to_string()),
            "{os:?}"
        );
    }
}

#[test]
fn off_for_a_service_installed_before_the_job_root_still_deletes_the_service() {
    let i = runner_service(Os::Windows, "box");
    let root = runner_service::job_root(&i).unwrap().display().to_string();
    let plan = runner_service::uninstall(&i, false);
    let revoke = plan
        .iter()
        .find(|a| matches!(a, Action::Run { args, .. } if args.first() == Some(&root)))
        .expect("the job root grant is taken back");
    assert!(
        matches!(revoke, Action::Run { tolerate, .. } if *tolerate == Tolerate::Codes(vec![2, 3])),
        "only a missing job root is fine, not access denied (5): {revoke}"
    );
    let revoked = position(&plan, |a| a == revoke)[0];
    let deleted = position(&plan, |a| {
        matches!(a, Action::Run { program, args, .. }
            if program == "sc.exe" && args.first().is_some_and(|w| w == "delete"))
    });
    assert_eq!(deleted.len(), 1);
    assert!(revoked < deleted[0]);
}

#[test]
fn job_root_is_refused_without_service_and_on_other_systems() {
    let refusal = runner_service::job_root_refusal;
    assert_eq!(refusal(false, false, false), None);
    assert_eq!(refusal(true, true, true), None);
    let by_hand = refusal(true, false, true).unwrap();
    assert!(by_hand.contains("--job-root needs --service"), "{by_hand}");
    let other = refusal(true, true, false).unwrap();
    assert!(other.contains("Windows runner service only"), "{other}");
}

#[test]
fn leftover_job_roots_are_the_directories_under_the_parent() {
    let dir = std::env::temp_dir().join(format!("lr-job-roots-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("box")).unwrap();
    std::fs::write(dir.join("stray.txt"), "x").unwrap();
    assert!(runner_service::leftover_job_roots(&dir.join("none")).is_empty());
    assert_eq!(
        runner_service::leftover_job_roots(&dir),
        vec![dir.join("box")]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn service_notes_name_what_the_service_lacks_and_never_print_a_value() {
    use lr_cli::runner_config::SecretFrom;
    use std::collections::BTreeMap;
    let secrets = BTreeMap::from([
        (
            "registry".to_string(),
            SecretFrom::Env("LR_FAKE_VAR".into()),
        ),
        (
            "signing".to_string(),
            SecretFrom::Keychain("release".into()),
        ),
    ]);
    for os in ALL {
        let i = runner_service(os, "box");
        let notes = runner_service::service_notes(&i, &["docker".into()], &secrets).join("\n");
        assert!(notes.contains("without a drain"), "{os:?}: {notes}");
        assert!(notes.contains("[secret.registry]") && notes.contains("env:LR_FAKE_VAR"));
        assert!(
            !notes.contains("signing"),
            "only env: secrets are warned about"
        );
        assert!(notes.contains("declares `docker`"), "{os:?}: {notes}");
        assert_eq!(
            notes.contains("have your PATH"),
            os == Os::Windows,
            "{os:?}"
        );
        assert_eq!(notes.contains("DOMAIN"), os == Os::Windows, "{os:?}");
    }
    let plain =
        runner_service::service_notes(&runner_service(Os::Linux, "box"), &[], &BTreeMap::new());
    assert_eq!(plain.len(), 1, "{plain:?}");
}

#[test]
fn a_file_secret_is_read_by_the_windows_service_account_and_taken_back() {
    let file = PathBuf::from("/secure/registry.token");
    for os in ALL {
        let i = RunnerServiceInputs {
            secret_files: vec![file.clone()],
            ..runner_service(os, "box")
        };
        let on = runs(&runner_service::install(&i)).join("\n");
        let off = runs(&runner_service::uninstall(&i, false)).join("\n");
        let account = runner_service::account(&i);
        let grant = format!("icacls {} /grant {account}:(R)", file.display());
        let remove = format!("icacls {} /remove {account}", file.display());
        assert_eq!(on.contains(&grant), os == Os::Windows, "{os:?}: {on}");
        assert_eq!(off.contains(&remove), os == Os::Windows, "{os:?}: {off}");
    }
}

#[test]
fn a_secret_file_taken_out_of_the_config_is_still_taken_back_from_the_service_account() {
    let kept = PathBuf::from("/secure/kept.token");
    let gone = PathBuf::from("/secure/gone.token");
    let i = RunnerServiceInputs {
        secret_files: vec![kept.clone()],
        granted_files: vec![kept.clone(), gone.clone()],
        ..runner_service(Os::Windows, "box")
    };
    let account = runner_service::account(&i);
    let remove_gone = format!("icacls {} /remove {account}", gone.display());
    let record = runner_service::grants_record(&i);
    let on = runner_service::install(&i);
    assert!(runs(&on).contains(&remove_gone), "{on:?}");
    let writes = written(&on);
    let first = &writes
        .iter()
        .find(|(p, _)| *p == record)
        .expect("the record is written")
        .1;
    assert!(
        first.contains("gone.token") && first.contains("kept.token"),
        "{first}"
    );
    let last = &writes.iter().rfind(|(p, _)| *p == record).unwrap().1;
    assert!(
        last.contains("kept.token") && !last.contains("gone.token"),
        "{last}"
    );
    let off = runner_service::uninstall(&i, false);
    assert!(runs(&off).contains(&remove_gone), "{off:?}");
    assert!(runs(&off).contains(&format!("icacls {} /remove {account}", kept.display())));
    assert_eq!(off.last(), Some(&Action::RemoveFile(record)));
    let nothing = runner_service(Os::Windows, "box");
    assert!(
        written(&runner_service::install(&nothing))
            .iter()
            .all(|(p, _)| *p != runner_service::grants_record(&nothing)),
        "no secret files, no record"
    );
    for os in [Os::Linux, Os::MacOs] {
        let plan = runner_service::install(&RunnerServiceInputs {
            granted_files: vec![gone.clone()],
            ..runner_service(os, "box")
        });
        assert!(!runs(&plan).iter().any(|r| r.contains("icacls")), "{os:?}");
    }
}

#[test]
fn the_record_of_granted_files_survives_a_round_trip_and_a_missing_or_broken_one_is_empty() {
    let dir = std::env::temp_dir().join(format!("lr-grants-record-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let i = RunnerServiceInputs {
        state_dir: dir.clone(),
        secret_files: vec![PathBuf::from("/a b/c.token")],
        ..runner_service(Os::Windows, "box")
    };
    let record = runner_service::grants_record(&i);
    assert_eq!(
        runner_service::read_grants_record(&record),
        Vec::<PathBuf>::new()
    );
    for (path, contents) in written(&runner_service::install(&i)) {
        if path == record {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
    }
    assert_eq!(
        runner_service::read_grants_record(&record),
        vec![PathBuf::from("/a b/c.token")]
    );
    std::fs::write(&record, "not json").unwrap();
    assert!(runner_service::read_grants_record(&record).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_missing_secret_file_is_named_and_a_present_one_is_never_read_into_the_notes() {
    use lr_cli::runner_config::SecretFrom;
    use std::collections::BTreeMap;
    let dir = std::env::temp_dir().join(format!("lr-secret-notes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let present = dir.join("present.token");
    std::fs::write(&present, "fake-value-not-for-output").unwrap();
    let missing = dir.join("missing.token");
    let secrets = BTreeMap::from([
        ("a".to_string(), SecretFrom::File(present.clone())),
        ("b".to_string(), SecretFrom::File(missing.clone())),
    ]);
    for os in ALL {
        let notes = runner_service::service_notes(&runner_service(os, "box"), &[], &secrets);
        let text = notes.join("\n");
        assert!(text.contains("the file does not exist"), "{os:?}: {text}");
        assert!(
            text.contains(&missing.display().to_string()),
            "{os:?}: {text}"
        );
        assert!(
            !text.contains("fake-value-not-for-output"),
            "{os:?}: {text}"
        );
        assert_eq!(
            text.contains("gets read access to the file"),
            os == Os::Windows,
            "{os:?}: {text}"
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_secret_file_other_users_can_read_is_reported() {
    use lr_cli::runner_config::SecretFrom;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("lr-secret-mode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("token");
    std::fs::write(&file, "fake").unwrap();
    let secrets = BTreeMap::from([("a".to_string(), SecretFrom::File(file.clone()))]);
    let i = runner_service(Os::Linux, "box");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let loose = runner_service::service_notes(&i, &[], &secrets).join("\n");
    assert!(loose.contains("other users can read the file"), "{loose}");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let tight = runner_service::service_notes(&i, &[], &secrets).join("\n");
    assert!(!tight.contains("other users"), "{tight}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_role_command_line_names_its_systemd_user_unit() {
    use lr_cli::os_service::autostart::unit_for_argv;
    let v = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
    assert_eq!(
        unit_for_argv(&v("hub run --background")).as_deref(),
        Some("al-localrunner-hub.service")
    );
    assert_eq!(
        unit_for_argv(&v("runner run --name box --background")).as_deref(),
        Some("al-localrunner-runner-box.service")
    );
    assert_eq!(
        unit_for_argv(&v("runner run --background")).as_deref(),
        Some("al-localrunner-runner.service")
    );
    assert_eq!(unit_for_argv(&v("broker run --background")), None);
    assert_eq!(unit_for_argv(&[]), None);
}

#[test]
fn a_background_role_lets_go_of_its_standard_streams_unless_a_service_manager_owns_them() {
    use lr_cli::os_service::releases_standard_streams;
    let none = |_: &str| None::<String>;
    assert!(releases_standard_streams(none));
    assert!(!releases_standard_streams(
        |n| (n == "JOURNAL_STREAM").then(|| "8:1".to_string())
    ));
    assert!(!releases_standard_streams(
        |n| (n == "XPC_SERVICE_NAME").then(|| "com.al-localrunner.hub".to_string())
    ));
    assert!(releases_standard_streams(
        |n| (n == "XPC_SERVICE_NAME").then(|| "0".to_string())
    ));
}

#[test]
fn the_launchd_agent_of_a_role_is_found_by_its_command_line() {
    use lr_cli::os_service::autostart::agent_for_argv;
    let argv = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let home = std::path::Path::new("/Users/me");
    let (label, plist) = agent_for_argv(&argv(&["hub", "run", "--background"]), home).unwrap();
    assert_eq!(label, "com.al-localrunner.hub");
    assert_eq!(
        plist,
        std::path::Path::new("/Users/me/Library/LaunchAgents/com.al-localrunner.hub.plist")
    );
    let (label, _) = agent_for_argv(&argv(&["runner", "run", "--name", "r1"]), home).unwrap();
    assert_eq!(label, "com.al-localrunner.runner-r1");
    assert!(agent_for_argv(&argv(&["broker", "run"]), home).is_none());
}

#[test]
fn restarting_a_runner_service_is_the_service_managers_restart_on_each_os() {
    use lr_cli::os_service::plans::restart_runner_service;
    assert_eq!(
        runs(&restart_runner_service(
            Os::Linux,
            "al-localrunner-runner-r1"
        )),
        ["systemctl restart al-localrunner-runner-r1.service"]
    );
    let mac = restart_runner_service(Os::MacOs, "com.al-localrunner.runner-r1");
    let [Action::RaiseOpenFiles {
        reload, otherwise, ..
    }] = &mac[..]
    else {
        panic!("a loaded service starts once, not twice: {mac:?}");
    };
    assert_eq!(
        runs(reload),
        [
            "launchctl bootout system/com.al-localrunner.runner-r1",
            "launchctl bootstrap system /Library/LaunchDaemons/com.al-localrunner.runner-r1.plist"
        ]
    );
    assert_eq!(
        runs(otherwise),
        ["launchctl kickstart -k system/com.al-localrunner.runner-r1"]
    );
    assert_eq!(
        runs(&restart_runner_service(Os::Windows, "AlLocalRunner-r1")),
        ["net stop AlLocalRunner-r1", "sc.exe start AlLocalRunner-r1"]
    );
}

#[test]
fn only_the_code_of_a_missing_service_says_that_a_runner_is_no_service() {
    use lr_cli::os_service::runner_service::sc_registered;
    assert_eq!(sc_registered(Some(0)), Ok(true));
    assert_eq!(sc_registered(Some(1060)), Ok(false));
    let refused = sc_registered(Some(5)).unwrap_err();
    assert!(refused.contains("code 5"), "{refused}");
    assert!(sc_registered(None).is_err());
}

#[test]
fn a_runner_service_that_does_not_restart_gives_exit_code_1_and_the_others_still_restart() {
    use lr_cli::commands::service_cmd::restart_runner_services_on;
    struct Seen(RefCell<Vec<String>>);
    impl System for Seen {
        fn apply(&self, action: &Action) -> Result<(), String> {
            let line = action.to_string();
            self.0.borrow_mut().push(line.clone());
            match line.contains("-r1") {
                true => Err("unit not found".into()),
                false => Ok(()),
            }
        }
    }
    let system = Seen(RefCell::new(Vec::new()));
    let names = ["r1".to_string(), "r2".to_string()];
    let quiet = |_: &str| {};
    assert_eq!(
        restart_runner_services_on(&system, Os::Linux, &names, &quiet),
        1
    );
    assert_eq!(system.0.borrow().len(), 3);
    let system = Seen(RefCell::new(Vec::new()));
    assert_eq!(
        restart_runner_services_on(&system, Os::Linux, &names[1..], &quiet),
        0
    );
}

#[test]
fn install_service_without_start_registers_the_service_and_leaves_it_stopped() {
    for os in ALL {
        let full = runs(&install_service(&inputs(os)));
        let held = runs(&install_service_no_start(&inputs(os)));
        match os {
            Os::Windows => {
                assert!(
                    full.last().unwrap().starts_with("sc.exe start "),
                    "{full:?}"
                );
                assert!(
                    held.iter().all(|r| !r.starts_with("sc.exe start ")),
                    "{held:?}"
                );
                assert!(
                    held.iter().any(|r| r.contains("start= auto")),
                    "{os:?}: still started at boot: {held:?}"
                );
            }
            Os::Linux => {
                assert!(full.last().unwrap().contains("enable --now"), "{full:?}");
                let last = held.last().unwrap();
                assert!(
                    last.starts_with("systemctl enable ") && !last.contains("--now"),
                    "{held:?}"
                );
            }
            Os::MacOs => {
                assert!(full.last().unwrap().contains("bootstrap"), "{full:?}");
                assert!(held.iter().all(|r| !r.contains("bootstrap")), "{held:?}");
            }
        }
        assert_eq!(
            held.iter()
                .filter(|r| r.starts_with("chown") || r.starts_with("useradd"))
                .count(),
            full.iter()
                .filter(|r| r.starts_with("chown") || r.starts_with("useradd"))
                .count(),
            "{os:?}: the rest of the installation is the same"
        );
    }
}

#[test]
fn start_service_starts_only_the_broker_service() {
    let windows = runs(&start_service(Os::Windows));
    assert_eq!(windows.len(), 1);
    assert!(windows[0].starts_with("sc.exe start "), "{windows:?}");
    let linux = runs(&start_service(Os::Linux));
    assert_eq!(
        linux,
        vec!["systemctl start al-localrunner-broker.service".to_string()]
    );
    let mac = runs(&start_service(Os::MacOs));
    assert_eq!(mac.len(), 1);
    assert!(
        mac[0].starts_with("launchctl bootstrap system /Library/LaunchDaemons/"),
        "{mac:?}"
    );
}

fn broker_definition(os: Os, owner: Option<&str>) -> String {
    let plan = install_service(&ServiceInputs {
        owner: owner.map(PathBuf::from),
        ..inputs(os)
    });
    match os {
        Os::Windows => plan
            .iter()
            .find_map(|a| match a {
                Action::Run { args, .. } if args.first().is_some_and(|w| w == "create") => {
                    let at = args.iter().position(|w| w == "DisplayName=")?;
                    args.get(at + 1).cloned()
                }
                _ => None,
            })
            .unwrap(),
        _ => written(&plan).pop().unwrap().1,
    }
}

#[test]
fn the_broker_service_definition_names_the_installation_that_installed_it() {
    let dir = "/home/al ex/state & <more>";
    for os in ALL {
        let named = broker_definition(os, Some(dir));
        assert_eq!(
            definition_owner(os, &named).as_deref(),
            Some(dir),
            "{os:?}: {named}"
        );
        let plain = broker_definition(os, None);
        assert_eq!(definition_owner(os, &plain), None, "{os:?}: {plain}");
    }
}

#[test]
fn only_a_definition_that_names_another_state_directory_is_foreign() {
    let mine = Path::new("/home/alex/.local/share/al-localrunner");
    let other = "/home/bob/.local/share/al-localrunner";
    for os in ALL {
        let theirs = broker_definition(os, Some(other));
        assert!(owned_by_another(os, Some(&theirs), mine), "{os:?}");
        let own = broker_definition(os, mine.to_str());
        assert!(!owned_by_another(os, Some(&own), mine), "{os:?}");
        let old = broker_definition(os, None);
        assert!(!owned_by_another(os, Some(&old), mine), "{os:?}");
        assert!(!owned_by_another(os, None, mine), "{os:?}");
    }
    let unit = "[Service]\nExecStart=\"/usr/local/libexec/al-localrunner/localrunner\" \"broker\" \"run\" \"--service\" \"--state-dir\" \"/var/lib/al-localrunner\"\n";
    assert!(!owned_by_another(Os::Linux, Some(unit), mine));
    assert!(!owned_by_another(
        Os::Windows,
        Some("Al.LocalRunner broker"),
        mine
    ));
    let windows = broker_definition(
        Os::Windows,
        Some(r"C:\Users\Alex\AppData\Local\Al.LocalRunner"),
    );
    let same = Path::new(r"c:\users\alex\appdata\local\al.localrunner\");
    assert!(!owned_by_another(Os::Windows, Some(&windows), same));
}

struct Launchd {
    done: RefCell<Vec<String>>,
    bootstrap_fails: std::cell::Cell<u32>,
    loaded: bool,
    pauses: std::cell::Cell<u32>,
}

impl Launchd {
    fn failing(times: u32, loaded: bool) -> Launchd {
        Launchd {
            done: RefCell::new(Vec::new()),
            bootstrap_fails: std::cell::Cell::new(times),
            loaded,
            pauses: std::cell::Cell::new(0),
        }
    }

    fn bootstraps(&self) -> usize {
        let done = self.done.borrow();
        done.iter().filter(|a| a.contains("bootstrap")).count()
    }
}

impl System for Launchd {
    fn apply(&self, action: &Action) -> Result<(), String> {
        self.done.borrow_mut().push(action.to_string());
        let Action::Run { program, args, .. } = action else {
            return Ok(());
        };
        match args.first().map(String::as_str) {
            Some("bootstrap") if program == "launchctl" && self.bootstrap_fails.get() > 0 => {
                self.bootstrap_fails.set(self.bootstrap_fails.get() - 1);
                Err("exit code 5: Bootstrap failed: 5: Input/output error".into())
            }
            Some("print") if !self.loaded => Err("exit code 113: Could not find service".into()),
            _ => Ok(()),
        }
    }

    fn pause(&self, _by: std::time::Duration) {
        self.pauses.set(self.pauses.get() + 1);
    }
}

fn mac_plans_with_a_bootstrap() -> Vec<Vec<Action>> {
    let exe = Path::new("/new/localrunner");
    let binary = Path::new("/usr/local/libexec/al-localrunner/localrunner");
    vec![
        install_service(&inputs(Os::MacOs)),
        update_service(Os::MacOs, exe, binary),
        runner_service::install(&runner_service(Os::MacOs, "box")),
        autostart_on(&autostart(Os::MacOs, Entry::Hub)),
    ]
}

#[test]
fn bootstrap_is_retried_until_launchd_has_removed_the_old_service() {
    for plan in mac_plans_with_a_bootstrap() {
        let system = Launchd::failing(3, false);
        apply_all(&system, &plan).unwrap();
        assert_eq!(system.bootstraps(), 4, "{plan:#?}");
        assert_eq!(system.pauses.get(), 3);
    }
}

#[test]
fn a_bootstrap_that_keeps_failing_is_given_up_after_a_bounded_time() {
    let system = Launchd::failing(u32::MAX, true);
    let plan = &mac_plans_with_a_bootstrap()[1];
    let err = apply_all(&system, plan).unwrap_err();
    assert!(err.contains("Bootstrap failed"), "{err}");
    assert_eq!(system.bootstraps(), 60);
    assert_eq!(system.pauses.get(), 59);
}

#[test]
fn start_service_accepts_a_failed_bootstrap_only_of_a_loaded_service() {
    let plan = start_service(Os::MacOs);
    let loaded = Launchd::failing(u32::MAX, true);
    apply_all(&loaded, &plan).unwrap();
    assert_eq!(loaded.bootstraps(), 1);
    assert!(loaded
        .done
        .borrow()
        .iter()
        .any(|a| a.contains("print system/com.al-localrunner.broker")));
    let absent = Launchd::failing(u32::MAX, false);
    let err = apply_all(&absent, &plan).unwrap_err();
    assert!(err.contains("Bootstrap failed"), "{err}");
}

#[test]
fn update_service_retries_its_last_step() {
    let system = Launchd::failing(2, false);
    let report = lr_cli::commands::service_cmd::update_service_on(
        &system,
        Os::MacOs,
        Path::new("/new/localrunner"),
        Path::new("/svc/localrunner"),
        &|_: &Path| Some("0.1.0".to_string()),
        "0.1.1",
    )
    .unwrap();
    assert!(!report.unchanged);
    assert_eq!(system.bootstraps(), 3);
}

const SERVICE_BINARY: &str = "/usr/local/libexec/al-localrunner/localrunner";

fn given_to_root(path: &str) -> String {
    format!("give {path} to root and close it to other writers, unless it is a link")
}

#[test]
fn the_service_binary_and_its_directory_belong_to_root_after_install_and_update() {
    for os in [Os::Linux, Os::MacOs] {
        let install = install_service(&inputs(os));
        let update = update_service(os, Path::new("/new/localrunner"), Path::new(SERVICE_BINARY));
        for plan in [install, update] {
            let replaced = position(&plan, |a| {
                matches!(a, Action::Copy { .. } | Action::ReplaceBinary { .. })
            });
            let dir = "/usr/local/libexec/al-localrunner";
            let given = |path: &str| position(&plan, |a| a.to_string() == given_to_root(path));
            let started = position(&plan, |a| {
                matches!(a, Action::Run { program, args, .. }
                    if (program == "launchctl" && args[0] == "bootstrap")
                        || (program == "systemctl" && ["start", "enable"].contains(&args[0].as_str())))
            });
            assert_eq!(
                (given(dir).len(), given(SERVICE_BINARY).len()),
                (1, 1),
                "{plan:#?}"
            );
            assert!(given(dir)[0] < replaced[0], "{plan:#?}");
            assert!(replaced[0] < given(SERVICE_BINARY)[0], "{plan:#?}");
            assert!(given(SERVICE_BINARY)[0] < started[0], "{plan:#?}");
            assert!(
                !plan.iter().any(|a| matches!(a, Action::Copy { .. })),
                "a copy writes through a link: {plan:#?}"
            );
        }
    }
    let windows = update_service(
        Os::Windows,
        Path::new("/new/localrunner"),
        Path::new("/svc/localrunner"),
    );
    assert!(!runs(&windows).iter().any(|r| r.starts_with("ch")));
}

fn facts_of(owner: &str, writers: &[&str]) -> Facts {
    Facts {
        link: false,
        owner: Some(owner.into()),
        writers: Some(writers.iter().map(|w| w.to_string()).collect()),
        hard_links: 1,
    }
}

#[test]
fn a_service_binary_another_user_can_replace_is_named() {
    let root = || facts_of("0", &[]);
    let dir = PathBuf::from("/usr/local/libexec/al-localrunner");
    let binary = dir.join("localrunner");
    let chain = |binary_facts: Facts, dir_facts: Facts| {
        vec![
            (binary.clone(), binary_facts),
            (dir.clone(), dir_facts),
            (PathBuf::from("/usr/local/libexec"), root()),
        ]
    };
    assert_eq!(judge_service_binary(&chain(root(), root())), None);
    let owned = judge_service_binary(&chain(facts_of("501", &[]), root())).unwrap();
    assert!(owned.contains("localrunner is owned by uid 501"), "{owned}");
    let open = judge_service_binary(&chain(root(), facts_of("0", &["group"]))).unwrap();
    assert!(
        open.contains("al-localrunner is writable by group"),
        "{open}"
    );
    let mut link = facts_of("0", &["group", "others"]);
    link.link = true;
    assert_eq!(judge_service_binary(&chain(root(), link)), None);
}

#[test]
fn every_service_definition_gives_its_jobs_a_soft_open_file_limit_of_4096() {
    let mac = "<key>SoftResourceLimits</key>\n  <dict>\n    <key>NumberOfFiles</key>\n    <integer>4096</integer>\n  </dict>";
    let linux = "\nLimitNOFILE=4096:524288\n";
    for os in [Os::Linux, Os::MacOs] {
        let plans = [
            install_service(&inputs(os)),
            runner_service::install(&runner_service(os, "box")),
            autostart_on(&autostart(os, Entry::Runner(Some("box".into())))),
        ];
        for plan in plans {
            let (path, definition) = written(&plan).pop().unwrap();
            let limit = if os == Os::MacOs { mac } else { linux };
            assert!(
                definition.contains(limit),
                "{}: {definition}",
                path.display()
            );
        }
    }
}

#[test]
fn an_installed_definition_is_raised_to_4096_open_files_and_never_lowered() {
    let unit = |limit: &str| format!("[Unit]\n\n[Service]\n{limit}ExecStart=x\n");
    let added = with_open_files(Os::Linux, &unit("")).unwrap();
    assert!(
        added.contains("[Service]\nLimitNOFILE=4096:524288\n"),
        "{added}"
    );
    assert_eq!(with_open_files(Os::Linux, &added), None);
    let low = with_open_files(Os::Linux, &unit("LimitNOFILE=1024:1048576\n")).unwrap();
    assert!(low.contains("\nLimitNOFILE=4096:1048576\n"), "{low}");
    for kept in ["65536", "infinity", "8192:16384"] {
        let text = unit(&format!("LimitNOFILE={kept}\n"));
        assert_eq!(with_open_files(Os::Linux, &text), None, "{kept}");
    }

    let plist =
        |extra: &str| format!("<plist version=\"1.0\">\n<dict>\n{extra}</dict>\n</plist>\n");
    let limits = |n: u32| {
        format!(
            "  <key>SoftResourceLimits</key>\n  <dict>\n    <key>NumberOfFiles</key>\n    <integer>{n}</integer>\n  </dict>\n"
        )
    };
    assert_eq!(
        with_open_files(Os::MacOs, &plist("")),
        Some(plist(&limits(4096)))
    );
    assert_eq!(
        with_open_files(Os::MacOs, &plist(&limits(256))),
        Some(plist(&limits(4096)))
    );
    assert_eq!(with_open_files(Os::MacOs, &plist(&limits(10240))), None);
    let cpu_only = plist("  <key>SoftResourceLimits</key>\n  <dict>\n  </dict>\n");
    let raised = with_open_files(Os::MacOs, &cpu_only).unwrap();
    assert!(raised.contains("<integer>4096</integer>"), "{raised}");
    assert_eq!(with_open_files(Os::MacOs, &raised), None);
}

#[test]
fn update_and_restart_raise_the_limit_of_a_service_that_is_already_installed() {
    let raises = |plan: &[Action], path: &str| {
        position(
            plan,
            |a| matches!(a, Action::RaiseOpenFiles { path: p, .. } if p == Path::new(path)),
        )
    };
    for (os, broker, runner) in [
        (
            Os::Linux,
            "/etc/systemd/system/al-localrunner-broker.service",
            "/etc/systemd/system/al-localrunner-runner-box.service",
        ),
        (
            Os::MacOs,
            "/Library/LaunchDaemons/com.al-localrunner.broker.plist",
            "/Library/LaunchDaemons/com.al-localrunner.runner-box.plist",
        ),
    ] {
        let update = update_service(os, Path::new("/new"), Path::new(SERVICE_BINARY));
        assert_eq!(raises(&update, broker).len(), 1, "{update:#?}");
        assert!(raises(&update, broker)[0] < update.len() - 1);
        let service = runner_service::service_name(os, "box");
        let restart = restart_runner_service(os, &service);
        assert_eq!(raises(&restart, runner), [0], "{restart:#?}");
    }
}

#[test]
fn raising_a_definition_rewrites_the_file_and_reloads_it_only_when_it_changed() {
    let dir = std::env::temp_dir().join(format!("lr-nofile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.service");
    std::fs::write(&path, "[Service]\nExecStart=x\n").unwrap();
    let (reloaded, restarted) = (dir.join("reloaded"), dir.join("restarted"));
    let raise = Action::RaiseOpenFiles {
        path: path.clone(),
        reload: vec![Action::CreateDir(reloaded.clone())],
        otherwise: vec![Action::CreateDir(restarted.clone())],
    };
    OsSystem.apply(&raise).unwrap();
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("LimitNOFILE=4096"));
    assert!(reloaded.is_dir() && !restarted.exists());
    std::fs::remove_dir(&reloaded).unwrap();
    OsSystem.apply(&raise).unwrap();
    assert!(restarted.is_dir() && !reloaded.exists());
    OsSystem
        .apply(&Action::RaiseOpenFiles {
            path: dir.join("none.service"),
            reload: Vec::new(),
            otherwise: Vec::new(),
        })
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_definition_that_was_not_reloaded_keeps_its_old_text_and_is_raised_again() {
    let dir = std::env::temp_dir().join(format!("lr-nofile-again-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.service");
    let old = "[Service]\nExecStart=x\n";
    std::fs::write(&path, old).unwrap();
    let (source, copied) = (dir.join("source"), dir.join("copied"));
    let raise = Action::RaiseOpenFiles {
        path: path.clone(),
        reload: vec![Action::Copy {
            from: source.clone(),
            to: copied.clone(),
        }],
        otherwise: Vec::new(),
    };
    let e = OsSystem.apply(&raise).unwrap_err();
    assert!(e.contains("copied"), "{e}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
    std::fs::write(&source, "").unwrap();
    OsSystem.apply(&raise).unwrap();
    assert!(copied.is_file(), "it is reloaded");
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("LimitNOFILE=4096"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[derive(Default)]
struct Raises(std::sync::Mutex<Vec<(PathBuf, Vec<String>)>>);

impl System for Raises {
    fn apply(&self, action: &Action) -> Result<(), String> {
        let Action::RaiseOpenFiles { path, reload, .. } = action else {
            panic!("only a definition is raised: {action}");
        };
        self.0.lock().unwrap().push((path.clone(), runs(reload)));
        Ok(())
    }
}

impl Raises {
    fn take(&self) -> Vec<(PathBuf, Vec<String>)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

#[test]
fn an_old_autostart_entry_is_raised_before_its_stopped_role_starts() {
    let system = Raises::default();
    let unit = Path::new("/home/alex/.config/systemd/user/al-localrunner-runner-box.service");
    for running in [None, Some(false), Some(true)] {
        raise_before_start(&system, Os::Linux, unit, 1000, running).unwrap();
        assert_eq!(
            system.take(),
            [(
                unit.to_path_buf(),
                vec!["systemctl --user daemon-reload".to_string()]
            )]
        );
    }
    let agent = Path::new("/Users/alex/Library/LaunchAgents/com.al-localrunner.runner-box.plist");
    raise_before_start(&system, Os::MacOs, agent, 501, Some(false)).unwrap();
    assert_eq!(
        system.take(),
        [(
            agent.to_path_buf(),
            vec![
                "launchctl bootout gui/501/com.al-localrunner.runner-box".to_string(),
                format!("launchctl bootstrap gui/501 {}", agent.display()),
            ]
        )]
    );
    for running in [None, Some(true)] {
        raise_before_start(&system, Os::MacOs, agent, 501, running).unwrap();
        assert!(system.take().is_empty(), "{running:?}");
    }
    raise_before_start(&system, Os::Windows, agent, 0, Some(false)).unwrap();
    assert!(system.take().is_empty());
}

#[test]
fn an_upgrade_raises_old_autostart_entries_of_this_installation_and_restarts_none() {
    let home = std::env::temp_dir().join(format!("lr-entries-{}", std::process::id()));
    for (os, reload, by_hand) in [
        (
            Os::Linux,
            vec!["systemctl --user daemon-reload".to_string()],
            "systemctl --user restart al-localrunner-runner-old.service",
        ),
        (
            Os::MacOs,
            Vec::new(),
            "launchctl bootout gui/1000/com.al-localrunner.runner-old; launchctl bootstrap gui/1000",
        ),
    ] {
        let entry = |name: &str| AutostartInputs {
            home: home.clone(),
            ..autostart(os, Entry::Runner(Some(name.into())))
        };
        let put = |a: &AutostartInputs, old: bool| {
            let (path, text) = written(&autostart_on(a)).pop().unwrap();
            let text = match (old, os) {
                (false, _) => text,
                (true, Os::Linux) => text.replace("LimitNOFILE=4096:524288\n", ""),
                (true, _) => text.replace("<integer>4096</integer>", "<integer>256</integer>"),
            };
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        };
        let old = entry("old");
        let path = put(&old, true);
        let current = entry("current");
        put(&current, false);
        let foreign = entry("foreign");
        put(
            &AutostartInputs {
                state_dir: PathBuf::from("/elsewhere"),
                ..foreign.clone()
            },
            true,
        );
        let system = Raises::default();
        let lines = raise_entries(&system, &[old, current, foreign, entry("none")]);
        assert_eq!(system.take(), [(path, reload)], "{os:?}");
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].1.contains("runner-old"), "{lines:?}");
        assert!(lines[0].1.contains(by_hand), "{lines:?}");
    }
    let windows = autostart(Os::Windows, Entry::Hub);
    assert!(raise_entries(&Raises::default(), &[windows]).is_empty());
    std::fs::remove_dir_all(&home).unwrap();
}

#[cfg(unix)]
#[test]
fn a_service_binary_behind_a_link_is_judged_by_what_the_link_leads_to() {
    use lr_cli::os_service::trust::service_binary_problem;
    use std::os::unix::fs::{symlink, PermissionsExt};
    let made = std::env::temp_dir().join(format!("lr-link-chain-{}", std::process::id()));
    std::fs::create_dir_all(&made).unwrap();
    let root = std::fs::canonicalize(&made).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::fs::create_dir_all(root.join("open")).unwrap();
    let target = root.join("open/real");
    std::fs::write(&target, "x").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o777)).unwrap();
    std::fs::set_permissions(root.join("open"), std::fs::Permissions::from_mode(0o777)).unwrap();
    symlink("../open/hop", root.join("bin/localrunner")).unwrap();
    symlink("real", root.join("open/hop")).unwrap();
    let found = service_binary_problem(&root.join("bin/localrunner"), usize::MAX).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    for path in ["open", "open/real"] {
        let path = root.join(path);
        assert!(
            found.contains(&format!("{} is ", path.display())),
            "{}: {found}",
            path.display()
        );
    }
}

#[cfg(unix)]
#[test]
fn closing_a_path_changes_neither_what_a_link_leads_to_nor_a_file_with_a_second_name() {
    use lr_cli::os_service::trust::close_to;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let root = std::env::temp_dir().join(format!("lr-close-to-{}", std::process::id()));
    std::fs::create_dir_all(root.join("theirs")).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().mode() & 0o777;
    let victim = root.join("theirs/secret");
    std::fs::write(&victim, "x").unwrap();
    for p in [&root.join("theirs"), &victim] {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let meta = std::fs::metadata(&victim).unwrap();
    let close = |p: &Path, dir: bool| close_to(p, dir, meta.uid(), meta.gid());
    let made = root.join("svc");
    close(&made, true).unwrap();
    assert_eq!(mode(&made), 0o755);
    symlink(&victim, made.join("file")).unwrap();
    symlink(root.join("theirs"), root.join("dir")).unwrap();
    for (link, dir) in [(made.join("file"), false), (root.join("dir"), true)] {
        let err = close(&link, dir).unwrap_err();
        assert!(err.contains("is a link"), "{err}");
    }
    std::fs::hard_link(&victim, made.join("second")).unwrap();
    let err = close(&made.join("second"), false).unwrap_err();
    assert!(err.contains("2 hard links"), "{err}");
    assert_eq!((mode(&victim), mode(&root.join("theirs"))), (0o700, 0o700));
    std::fs::remove_file(made.join("second")).unwrap();
    close(&victim, false).unwrap();
    assert_eq!(mode(&victim), 0o755);
    std::fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn closing_a_path_follows_no_link_another_user_could_have_put_on_the_way() {
    use lr_cli::os_service::trust::close_to;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    let root = std::env::temp_dir().join(format!("lr-close-way-{}", std::process::id()));
    let theirs = root.join("theirs/bin");
    std::fs::create_dir_all(&theirs).unwrap();
    let open = std::fs::Permissions::from_mode(0o777);
    std::fs::set_permissions(&root, open).unwrap();
    let victim = theirs.join("tool");
    std::fs::write(&victim, "x").unwrap();
    for p in [&theirs, &victim] {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    symlink(root.join("theirs"), root.join("way")).unwrap();
    let meta = std::fs::metadata(&victim).unwrap();
    let close = |p: &str, dir: bool| close_to(&root.join(p), dir, meta.uid(), meta.gid());
    for (path, dir) in [
        ("way/bin/tool", false),
        ("way/bin", true),
        ("way/new", true),
    ] {
        let err = close(path, dir).unwrap_err();
        assert!(err.contains("way is a link"), "{path}: {err}");
    }
    let mode = |p: &Path| std::fs::metadata(p).unwrap().mode() & 0o777;
    assert_eq!((mode(&theirs), mode(&victim)), (0o700, 0o700));
    assert!(!root.join("theirs/new").exists());
    close("made/on/the/way", true).unwrap();
    assert_eq!(mode(&root.join("made/on/the/way")), 0o755);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn root_runs_the_service_binary_only_as_the_service_account() {
    use lr_cli::commands::service_cmd::service_version_as;
    let ran = RefCell::new(Vec::new());
    let run = |_: &Path, ids: Option<(u32, u32)>| {
        ran.borrow_mut().push(ids);
        Some("0.1.0".to_string())
    };
    let ask = |root, account| service_version_as(Path::new("/svc/x"), root, account, run);
    assert_eq!(ask(true, None), None);
    assert_eq!(ask(true, Some((0, 0))), None);
    assert!(ran.borrow().is_empty());
    assert!(ask(true, Some((250, 251))).is_some());
    assert!(ask(false, Some((250, 251))).is_some());
    assert_eq!(*ran.borrow(), [Some((250, 251)), None]);
}

#[test]
fn an_unquoted_exec_start_is_read() {
    let state = Path::new("/var/lib/lr");
    for line in [
        "ExecStart=/opt/x/localrunner runner run --name box --service --state-dir /var/lib/lr",
        "ExecStart=-/opt/x/localrunner  runner run --state-dir '/var/lib/lr'",
    ] {
        assert_eq!(
            lr_cli::os_service::runner_service::service_program(
                Os::Linux,
                &format!("[Service]\n{line}\n"),
                state
            ),
            Some(Path::new("/opt/x/localrunner").to_path_buf()),
            "{line}"
        );
    }
}
