use lr_cli::os_service::launch::{
    launch_mode, started_line, system_restart, LaunchMode, Restart, ServiceProbe,
};
use lr_cli::os_service::Os;

#[derive(Default)]
struct Probe {
    system: Vec<&'static str>,
    user: Vec<&'static str>,
    windows: Vec<&'static str>,
}

impl ServiceProbe for Probe {
    fn system_unit_enabled(&self, unit: &str) -> bool {
        self.system.contains(&unit)
    }
    fn system_unit_state(&self, _unit: &str) -> Option<String> {
        None
    }
    fn system_unit_running(&self, _unit: &str) -> Option<bool> {
        None
    }
    fn user_unit_exists(&self, unit: &str) -> bool {
        self.user.contains(&unit)
    }
    fn windows_service_exists(&self, name: &str) -> bool {
        self.windows.contains(&name)
    }
    fn main_pid(&self, _mode: &LaunchMode) -> Option<u32> {
        None
    }
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| w.to_string()).collect()
}

#[test]
fn system_unit_wins_over_user_unit() {
    let probe = Probe {
        system: vec!["al-localrunner-hub.service"],
        user: vec!["al-localrunner-hub.service"],
        ..Probe::default()
    };
    assert_eq!(
        launch_mode(Os::Linux, &argv(&["hub", "run"]), &probe),
        LaunchMode::SystemUnit("al-localrunner-hub.service".into())
    );
}

#[test]
fn user_unit_when_no_system_unit() {
    let probe = Probe {
        user: vec!["al-localrunner-runner-box.service"],
        ..Probe::default()
    };
    assert_eq!(
        launch_mode(
            Os::Linux,
            &argv(&["runner", "run", "--name", "box"]),
            &probe
        ),
        LaunchMode::UserUnit("al-localrunner-runner-box.service".into())
    );
}

#[test]
fn manual_without_a_unit() {
    assert_eq!(
        launch_mode(Os::Linux, &argv(&["hub", "run"]), &Probe::default()),
        LaunchMode::Manual
    );
    assert_eq!(
        launch_mode(Os::Linux, &argv(&["broker", "run"]), &Probe::default()),
        LaunchMode::Manual
    );
}

#[test]
fn windows_service_of_a_runner_is_found_and_the_hub_stays_manual() {
    let probe = Probe {
        windows: vec!["AlLocalRunner-box"],
        ..Probe::default()
    };
    let mode = launch_mode(
        Os::Windows,
        &argv(&["runner", "run", "--name", "box"]),
        &probe,
    );
    assert!(matches!(mode, LaunchMode::WindowsService(_)), "{mode:?}");
    assert_eq!(
        launch_mode(Os::Windows, &argv(&["hub", "run"]), &probe),
        LaunchMode::Manual
    );
}

#[test]
fn a_pid_of_zero_is_never_printed() {
    assert_eq!(
        started_line(&argv(&["hub", "run"]), 0),
        "hub run: started (systemd unit al-localrunner-hub.service)"
    );
    assert_eq!(
        started_line(&argv(&["broker", "run"]), 0),
        "broker run: started (by its service manager)"
    );
    assert_eq!(
        started_line(&argv(&["hub", "run"]), 77),
        "hub run: started (pid 77)"
    );
}

#[test]
fn restart_of_a_system_unit_as_root_is_plain() {
    assert_eq!(
        system_restart("u.service", true, false, |_| panic!("no probe for root")),
        Restart::Run(argv(&["systemctl", "restart", "u.service"]))
    );
}

#[test]
fn restart_with_a_terminal_goes_through_sudo() {
    assert_eq!(
        system_restart("u.service", false, true, |_| panic!(
            "a terminal needs no probe"
        )),
        Restart::Run(argv(&["sudo", "systemctl", "restart", "u.service"]))
    );
}

#[test]
fn restart_without_a_terminal_uses_sudo_n_when_sudoers_allows() {
    let mut seen = Vec::new();
    let got = system_restart("u.service", false, false, |probe| {
        seen = probe.to_vec();
        true
    });
    assert_eq!(
        got,
        Restart::Run(argv(&["sudo", "-n", "systemctl", "restart", "u.service"]))
    );
    assert_eq!(
        seen,
        argv(&["sudo", "-n", "-l", "systemctl", "restart", "u.service"])
    );
}

#[test]
fn refused_sudo_gives_the_exact_command_for_a_human() {
    assert_eq!(
        system_restart("u.service", false, false, |_| false),
        Restart::ByHand("sudo systemctl restart u.service".into())
    );
}
