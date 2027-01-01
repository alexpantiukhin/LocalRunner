use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::profile_cmd::{hub_fits, Shape};
use lr_cli::commands::profile_summary::{
    compact_fit_lines, compact_secret_lines, fit_lines, Problem,
};
use lr_cli::commands::profile_summary::{run_warnings, summarize, summary_lines, verdict};
use lr_cli::commands::slow::Step;
use lr_cli::ipc_client::IpcClient;
use lr_cli::profiles_page::judge;
use lr_cli::profiles_view::rows;
use lr_core::{parse_profile_file, parse_profiles};
use lr_core::{Endpoint, Timestamp, Zone};
use lr_proto::{
    BrokerStatus, CliRead, CliReply, CliRequest, IpcChannel, IpcOpenReply, ReadReply, ReadRequest,
    RunnerFit, RunnerLiveness, PROTOCOL_VERSION,
};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

type Judge = Box<dyn Fn(&str, &lr_core::Requirements) -> Vec<RunnerFit> + Send>;

async fn fake_hub(brokers: &[&str], judge: Judge) -> (IpcClient, Arc<Mutex<Vec<CliRequest>>>) {
    fake_hub_held(watch::channel(true).1, brokers, judge).await
}

/// A hub that holds back every answer about the runners until `release` says so.
async fn fake_hub_held(
    mut release: watch::Receiver<bool>,
    brokers: &[&str],
    judge: Judge,
) -> (IpcClient, Arc<Mutex<Vec<CliRequest>>>) {
    let peer = |user: &str| Peer {
        endpoint: Endpoint::Ipc {
            os_user: user.into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer("alex"), peer("alex"));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let names: Vec<String> = brokers.iter().map(|b| b.to_string()).collect();
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let req: CliRequest = lr_proto::decode(frame.as_bytes()).unwrap();
            let reply = match &req {
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: names
                        .iter()
                        .map(|n| BrokerStatus {
                            name: n.clone(),
                            zone: Some(Zone::Lan),
                            available: true,
                            outbox: 0,
                            since: None,
                            version: None,
                        })
                        .collect(),
                },
                CliRequest::Read(CliRead {
                    broker: Some(b),
                    request: ReadRequest::Fits { needs },
                }) => CliReply::Read {
                    broker: b.clone(),
                    reply: ReadReply::Fits {
                        fits: judge(b, &needs.requirements),
                    },
                },
                other => panic!("profile check asked {other:?}"),
            };
            if matches!(req, CliRequest::Read(_)) {
                let _ = release.wait_for(|r| *r).await;
            }
            log.lock().unwrap().push(req);
            hub.send(Frame::json(&reply).unwrap()).await.unwrap();
        }
    });
    let client = IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel");
    (client, seen)
}

fn fit(runner: &str, reasons: &[&str], state: RunnerLiveness) -> RunnerFit {
    RunnerFit {
        runner: runner.into(),
        fits: reasons.is_empty(),
        reasons: reasons.iter().map(|r| r.to_string()).collect(),
        state,
        unmanaged: false,
        speed_milli: None,
        timeout_s: None,
        cpu: None,
    }
}

fn two_brokers() -> Judge {
    Box::new(|broker, _| match broker {
        "home" => vec![
            fit("r1", &[], RunnerLiveness::Online),
            fit(
                "r2",
                &[
                    "android-emulator not found",
                    "needs 512 MB, the runner has 256",
                ],
                RunnerLiveness::Stale,
            ),
        ],
        _ => vec![fit("vps", &[], RunnerLiveness::Offline)],
    })
}

fn any_requirements() -> lr_core::Requirements {
    lr_core::Requirements::from_profile(&parse_profiles(UNIT).unwrap()[0], None).unwrap()
}

const UNIT: &str =
    "[profile.unit]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 60\nmem_mb = 512\ncpu = 1\n";

const SHIP: &str = "[profile.ship]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"make {what}\"\ntimeout_s = 60\nmem_mb = 512\ncpu = 1\n[profile.ship.args.what]\none_of = [\"build\", \"deploy\"]\ndefault = \"build\"\n";

fn lines(text: &str) -> Vec<String> {
    let list: Vec<_> = parse_profiles(text)
        .unwrap()
        .iter()
        .map(summarize)
        .collect();
    summary_lines(&list)
}

#[test]
fn a_command_profile_is_summarized() {
    let text =
        "[profile.unit]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 900\nmem_mb = 4096\ncpu = 2\n";
    let p = summarize(&parse_profiles(text).unwrap()[0]);
    assert_eq!(p.command.as_deref(), Some("cargo test"));
    assert!(p.steps.is_empty());
    assert_eq!(p.platform_mode, "no platforms");
    let l = lines(text);
    assert!(
        l.contains(&"profile unit: no platforms, timeout 900 s".to_string()),
        "{l:?}"
    );
    assert!(l.contains(&"  command: cargo test".to_string()));
    assert!(l.contains(&"  resources: mem 4096 MB, cpu 2, zones local, shared".to_string()));
}

#[test]
fn a_steps_profile_lists_every_step() {
    let text = "[profile.gate]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ntimeout_s = 600\nsteps = [\n  { name = \"lint\", command = \"cargo clippy\", timeout_s = 60 },\n  { name = \"test\", command = \"cargo test\", timeout_s = 300 },\n]\n";
    let l = lines(text);
    assert!(
        l.contains(&"  step lint: cargo clippy (timeout 60 s)".to_string()),
        "{l:?}"
    );
    assert!(l.contains(&"  step test: cargo test (timeout 300 s)".to_string()));
}

#[test]
fn platforms_and_platform_tables_mean_with_platforms() {
    let texts = [
        "[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nplatforms = [\"linux\"]\n",
        "[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\n[profile.p.platform.ios]\ncommand = \"true\"\n",
        "[needs.n]\nplatforms = [\"linux\"]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\n[profile.p]\ncommand = \"true\"\ntimeout_s = 5\nneeds = \"n\"\n",
    ];
    for text in texts {
        let p = summarize(&parse_profiles(text).unwrap()[0]);
        assert_eq!(p.platform_mode, "with platforms", "{text}");
    }
    assert!(lines(texts[0])[0].contains("with platforms (linux)"));
}

#[test]
fn arguments_and_missing_resources() {
    let text =
        "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test {target}\"\ntimeout_s = 60\n[profile.t.args.target]\n";
    let l = lines(text);
    assert!(l.contains(&"  arguments: target".to_string()), "{l:?}");
    assert!(l.contains(&"  resources: zones local, shared".to_string()));
}

#[test]
fn the_summary_serializes_with_snake_case_keys() {
    let text = "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\n";
    let v = serde_json::to_value(summarize(&parse_profiles(text).unwrap()[0])).unwrap();
    assert!(v.get("platform_mode").is_some() && v.get("timeout_s").is_some());
}

#[test]
fn the_verdict_needs_a_profile_and_good_secrets() {
    let text = "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\n";
    let profiles = parse_profiles(text).unwrap();
    assert!(!verdict(&[], true));
    assert!(!verdict(&profiles, false));
    assert!(verdict(&profiles, true));
}

#[test]
fn labels_are_listed_and_serialized() {
    let text = "[profile.t]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nlabels = [\"work\", \"release\"]\n";
    let l = lines(text);
    assert!(l.contains(&"  labels: release, work".to_string()), "{l:?}");
    let v = serde_json::to_value(summarize(&parse_profiles(text).unwrap()[0])).unwrap();
    assert_eq!(v["labels"], serde_json::json!(["release", "work"]));
}

const GLUED: &str = "[profile.t]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"cargo test --no-fail-fast{? -p {pkg}}\"
timeout_s = 60
[profile.t.args.pkg]
one_of = [\"core\", \"cli\"]
";

#[test]
fn an_optional_segment_is_shown_expanded_with_every_argument_and_with_none() {
    let l = lines(GLUED);
    assert!(
        l.contains(
            &"  expanded, all arguments given: cargo test --no-fail-fast-p core".to_string()
        ),
        "{l:?}"
    );
    assert!(
        l.contains(&"  expanded, no argument given: cargo test --no-fail-fast".to_string()),
        "{l:?}"
    );
}

#[test]
fn a_required_argument_that_is_missing_is_reported_in_the_no_argument_case() {
    let text = "[profile.t]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"cargo test {pkg}{? -- {filter}}\"
timeout_s = 60
[profile.t.args.pkg]
pattern = \"[a-z]+\"
[profile.t.args.filter]
pattern = \"[a-z]+\"
";
    let l = lines(text);
    assert!(
        l.contains(&"  expanded, all arguments given: cargo test <pkg>-- <filter>".to_string()),
        "{l:?}"
    );
    assert!(
        l.iter()
            .any(|x| x.starts_with("  expanded, no argument given: ")),
        "{l:?}"
    );
}

#[test]
fn a_profile_without_an_optional_segment_has_no_expansions() {
    let text = "[profile.t]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"cargo test {pkg}\"
timeout_s = 60
[profile.t.args.pkg]
default = \"core\"
";
    assert!(summarize(&parse_profiles(text).unwrap()[0])
        .expansions
        .is_empty());
    assert!(!lines(text).iter().any(|x| x.contains("expanded")));
}

#[test]
fn zone_variants_and_declared_resources_are_shown() {
    let text = "[profile.hello]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
command = \"echo hello local\"
timeout_s = 60
tags = [\"vps\"]
exclusive = [\"gpu\"]
programs = [\"git\"]
[profile.hello.zone.remote]
command = \"echo hello remote\"
";
    let l = lines(text);
    assert!(
        l.contains(&"  zone remote: echo hello remote".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(
            &"  resources: tags vps, exclusive gpu, programs git, zones local, shared, remote"
                .to_string()
        ),
        "{l:?}"
    );
    assert!(!l.iter().any(|x| x.contains("none declared")), "{l:?}");
    let v = serde_json::to_value(summarize(&parse_profiles(text).unwrap()[0])).unwrap();
    assert_eq!(v["tags"], serde_json::json!(["vps"]));
    assert_eq!(v["zones"][0]["zone"], "remote");
}

#[test]
fn zone_variant_with_steps_lists_each_step() {
    let text = "[profile.g]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 60
steps = [{ name = \"a\", command = \"x\", timeout_s = 5 }]
[profile.g.zone.lan]
steps = [{ name = \"a\", command = \"y\", timeout_s = 5 }]
";
    let l = lines(text);
    assert!(
        l.contains(&"  zone lan, step a: y (timeout 5 s)".to_string()),
        "{l:?}"
    );
}

#[test]
fn variants_are_shown_with_their_filter() {
    let text = "[profile.t]
zones = [\"local\", \"shared\", \"lan\", \"remote\"]
timeout_s = 60
command = \"echo common\"
[profile.t.variant.linux-remote]
when = { zone = [\"lan\", \"remote\"], platforms = [\"linux\"] }
command = \"sh run.sh\"
";
    let l = lines(text);
    assert!(
        l.contains(
            &"  variant linux-remote (zone lan, remote; platforms linux): sh run.sh".to_string()
        ),
        "{l:?}"
    );
    let v = serde_json::to_value(summarize(&parse_profiles(text).unwrap()[0])).unwrap();
    assert_eq!(v["variants"][0]["name"], "linux-remote");
}

#[test]
fn the_own_programs_of_a_variant_are_shown() {
    let text = "[profile.t]
zones = [\"local\"]
timeout_s = 60
programs = [\"python\"]
command = \"python x.py\"
[profile.t.variant.mac]
when = { platforms = [\"macos\"] }
programs = [\"python3@3.12\"]
command = \"python3 x.py\"
[profile.t.variant.win]
when = { platforms = [\"windows\"] }
command = \"py x.py\"
";
    let l = lines(text);
    let line = "  variant mac (platforms macos), programs instead of the profile's: python3@3.12";
    assert!(l.contains(&line.to_string()), "{l:?}");
    let v = serde_json::to_value(summarize(&parse_profiles(text).unwrap()[0])).unwrap();
    assert_eq!(
        v["variants"][0]["programs"],
        serde_json::json!(["python3@3.12"])
    );
    assert!(v["variants"][1]["programs"].is_null());
}

#[test]
fn a_profile_that_leaves_values_to_the_run_says_which_flags_and_names_the_bound() {
    let text = "[profile.all]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 900\nmem_mb = 4096\ncpu = 2\n[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test {t}\"\nfull = \"all\"\n[profile.one.args.t]\n[profile.lone]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 60\n";
    let list: Vec<_> = parse_profiles(text)
        .unwrap()
        .iter()
        .map(summarize)
        .collect();
    let l = summary_lines(&list);
    assert!(
        l.contains(&"profile one: no platforms, timeout by the run".to_string()),
        "{l:?}"
    );
    assert!(
        l.contains(
            &"  the run must bring: --timeout, --mem, --cpu (upper bound: profile all)".to_string()
        ),
        "{l:?}"
    );
    assert!(l.contains(&"profile lone: no platforms, timeout 60 s".to_string()));
    assert!(
        l.contains(&"  the run must bring: --mem, --cpu".to_string()),
        "{l:?}"
    );
    let w = run_warnings(&list);
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(
        w[0].starts_with("profile lone leaves --mem, --cpu to the run"),
        "{}",
        w[0]
    );
    assert!(list[2].timeout_s.is_none());
}

#[tokio::test]
async fn profile_check_lists_every_runner_of_the_hub_with_fits_or_does_not_fit_and_reasons() {
    let (client, _) = fake_hub(&["home", "vps"], two_brokers()).await;
    let list = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &Shape::default())
        .await
        .unwrap();
    assert_eq!(
        fit_lines(&list),
        vec![
            "profile unit on the runners of the hub, as they are now:",
            "  broker home:",
            "    r1 (online): fits",
            "    r2 (stale): does not fit",
            "      android-emulator not found",
            "      needs 512 MB, the runner has 256",
            "  broker vps:",
            "    vps (offline): fits",
        ]
    );
}

#[tokio::test]
async fn profile_check_creates_no_order() {
    let (client, seen) = fake_hub(&["home", "vps"], two_brokers()).await;
    hub_fits(&client, &parse_profiles(UNIT).unwrap(), &Shape::default())
        .await
        .unwrap();
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|r| matches!(
            r,
            CliRequest::Brokers
                | CliRequest::Read(CliRead {
                    request: ReadRequest::Fits { .. },
                    ..
                })
        )),
        "{seen:?}"
    );
}

#[tokio::test]
async fn profile_check_json_carries_the_same_list() {
    let (client, _) = fake_hub(&["home", "vps"], two_brokers()).await;
    let list = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &Shape::default())
        .await
        .unwrap();
    let v = serde_json::to_value(&list).unwrap();
    assert_eq!(v[0]["profile"], "unit");
    assert_eq!(v[0]["brokers"][0]["broker"], "home");
    assert_eq!(
        v[0]["brokers"][0]["fits"],
        serde_json::to_value(two_brokers()("home", &any_requirements())).unwrap()
    );
    assert_eq!(v[0]["brokers"][1]["fits"][0]["state"], "offline");
}

#[tokio::test]
async fn profile_check_an_arg_that_selects_a_variant_changes_the_verdict() {
    let judge: Judge = Box::new(|_, req| {
        if req.commands.contains("make deploy") {
            vec![fit(
                "r1",
                &["command make deploy is not declared by the runner"],
                RunnerLiveness::Online,
            )]
        } else {
            vec![fit("r1", &[], RunnerLiveness::Online)]
        }
    });
    let (client, seen) = fake_hub(&["home"], judge).await;
    let profiles = parse_profiles(SHIP).unwrap();
    let plain = hub_fits(&client, &profiles, &Shape::default())
        .await
        .unwrap();
    let deploy = Shape {
        args: vec![("what".into(), "deploy".into())],
        ..Shape::default()
    };
    let shipped = hub_fits(&client, &profiles, &deploy).await.unwrap();
    assert!(plain[0].brokers.as_ref().unwrap()[0].fits[0].fits);
    assert!(!shipped[0].brokers.as_ref().unwrap()[0].fits[0].fits);
    let commands: Vec<Vec<String>> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(CliRead {
                request: ReadRequest::Fits { needs },
                ..
            }) => Some(needs.requirements.commands.iter().cloned().collect()),
            _ => None,
        })
        .collect();
    assert_eq!(
        commands,
        vec![
            vec!["make build".to_string()],
            vec!["make deploy".to_string()]
        ]
    );
}

#[tokio::test]
async fn profile_check_zones_narrow_the_requirements_sent_to_the_hub() {
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let local = Shape {
        zones: Some([Zone::Local].into()),
        ..Shape::default()
    };
    hub_fits(&client, &parse_profiles(UNIT).unwrap(), &local)
        .await
        .unwrap();
    let zones = seen.lock().unwrap().iter().find_map(|r| match r {
        CliRequest::Read(CliRead {
            request: ReadRequest::Fits { needs },
            ..
        }) => needs.requirements.zones.clone(),
        _ => None,
    });
    assert_eq!(zones, Some([Zone::Local].into()));
}

#[tokio::test]
async fn profile_check_a_profile_that_cannot_make_an_order_says_why_and_asks_nothing() {
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let shape = Shape {
        args: vec![("nope".into(), "1".into())],
        ..Shape::default()
    };
    let list = hub_fits(&client, &parse_profiles(SEVERAL).unwrap(), &shape)
        .await
        .unwrap();
    let lines = fit_lines(&list);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("profile multi on the runners of the hub: not checked: "),
        "{lines:?}"
    );
    assert!(lines[0].contains("unknown argument"), "{lines:?}");
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .all(|r| !matches!(r, CliRequest::Read(_))));
}

const NARROW: &str = "[profile.all]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test\"\ntimeout_s = 900\nmem_mb = 4096\ncpu = 4\n[profile.one]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"cargo test {t}\"\nfull = \"all\"\n[profile.one.args.t]\ndefault = \"x\"\n";

fn one() -> Vec<lr_core::Profile> {
    parse_profiles(NARROW)
        .unwrap()
        .into_iter()
        .filter(|p| p.name == "one")
        .collect()
}

fn by_memory() -> Judge {
    Box::new(|_, req| {
        if req.mem_mb > 1024 {
            vec![fit(
                "small",
                &[&format!("needs {} MB, the runner has 1024", req.mem_mb)],
                RunnerLiveness::Online,
            )]
        } else {
            vec![fit("small", &[], RunnerLiveness::Online)]
        }
    })
}

fn run(timeout_s: u64, mem_mb: u64, cpu: u32) -> Shape {
    Shape {
        run: lr_hub::RunResources {
            timeout_s: Some(timeout_s),
            mem_mb: Some(mem_mb),
            cpu: Some(cpu),
        },
        ..Shape::default()
    }
}

#[tokio::test]
async fn profile_check_a_profile_that_leaves_values_to_the_run_without_flags_is_not_checked_and_asks_nothing(
) {
    let (client, seen) = fake_hub(&["home"], by_memory()).await;
    let list = hub_fits(&client, &one(), &Shape::default()).await.unwrap();
    assert_eq!(
        fit_lines(&list),
        vec![
            "profile one on the runners of the hub: not checked: the run brings --timeout/--mem/--cpu; pass them to profile check as to submit"
        ]
    );
    let v = serde_json::to_value(&list).unwrap();
    assert!(v[0]["brokers"].is_null(), "{v}");
    assert_eq!(
        v[0]["left_to_run"],
        serde_json::json!(["--timeout", "--mem", "--cpu"])
    );
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .all(|r| !matches!(r, CliRequest::Read(_))));
}

#[tokio::test]
async fn profile_check_the_flags_of_the_run_change_the_verdict() {
    let (client, seen) = fake_hub(&["home"], by_memory()).await;
    let small = hub_fits(&client, &one(), &run(300, 512, 2)).await.unwrap();
    let big = hub_fits(&client, &one(), &run(300, 2048, 2)).await.unwrap();
    assert!(small[0].brokers.as_ref().unwrap()[0].fits[0].fits);
    assert!(!big[0].brokers.as_ref().unwrap()[0].fits[0].fits);
    let asked: Vec<(u64, u64, u32)> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(CliRead {
                request: ReadRequest::Fits { needs },
                ..
            }) => Some((
                needs.requirements.timeout_s,
                needs.requirements.mem_mb,
                needs.requirements.cpu,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(asked, vec![(300, 512, 2), (300, 2048, 2)]);
}

#[tokio::test]
async fn profile_check_flags_of_the_run_on_a_profile_that_declares_them_change_the_query_as_submit_does(
) {
    let (client, seen) = fake_hub(&["home"], by_memory()).await;
    let list = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &run(30, 2048, 3))
        .await
        .unwrap();
    assert!(!list[0].brokers.as_ref().unwrap()[0].fits[0].fits);
    let asked = seen.lock().unwrap().iter().find_map(|r| match r {
        CliRequest::Read(CliRead {
            request: ReadRequest::Fits { needs },
            ..
        }) => Some((
            needs.requirements.timeout_s,
            needs.requirements.mem_mb,
            needs.requirements.cpu,
        )),
        _ => None,
    });
    assert_eq!(asked, Some((30, 2048, 3)));
    let above = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &run(61, 512, 1))
        .await
        .unwrap();
    assert!(
        above[0]
            .error
            .as_deref()
            .unwrap()
            .contains("it only lowers"),
        "{above:?}"
    );
}

const LISTED: &str = "[profile.p]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nplatforms = [\"linux\"]\n[profile.p.platform.ios]\ncommand = \"true\"\n";
const UNLISTED: &str = "[profile.q]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\n";

#[test]
fn profile_check_refuses_an_unknown_platform() {
    let profiles = parse_profiles(LISTED).unwrap();
    let (refused, notes) =
        lr_cli::commands::profile_cmd::platform_findings(&profiles, Some("bogus"));
    assert!(notes.is_empty());
    assert_eq!(refused.len(), 1);
    assert!(
        refused[0].1.contains("bogus") && refused[0].1.contains("ios, linux"),
        "{}",
        refused[0].1
    );
}

#[test]
fn profile_check_accepts_a_listed_platform_silently() {
    let profiles = parse_profiles(LISTED).unwrap();
    let (refused, notes) = lr_cli::commands::profile_cmd::platform_findings(&profiles, Some("ios"));
    assert!(refused.is_empty() && notes.is_empty());
    let (refused, notes) = lr_cli::commands::profile_cmd::platform_findings(&profiles, None);
    assert!(refused.is_empty() && notes.is_empty());
}

#[test]
fn profile_check_notes_a_platform_on_a_profile_without_platforms() {
    let profiles = parse_profiles(UNLISTED).unwrap();
    let (refused, notes) =
        lr_cli::commands::profile_cmd::platform_findings(&profiles, Some("bogus"));
    assert!(refused.is_empty());
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].1.contains("lists no platforms")
            && notes[0].1.contains("platform label of the runners as is"),
        "{}",
        notes[0].1
    );
}

#[tokio::test]
async fn a_profile_refused_for_its_platform_is_not_asked_of_the_hub_again() {
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let profiles = parse_profiles(&format!("{LISTED}{UNLISTED}")).unwrap();
    let shape = Shape {
        platform: Some("bogus".into()),
        ..run(5, 512, 1)
    };
    let list = hub_fits(&client, &profiles, &shape).await.unwrap();
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].profile, "q");
    assert!(list[0].error.is_none(), "{list:?}");
    let reads = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| matches!(r, CliRequest::Read(_)))
        .count();
    assert_eq!(reads, 1);
}

fn slot(runner: &str) -> RunnerFit {
    RunnerFit {
        unmanaged: true,
        ..fit(
            runner,
            &["the runner takes only the slot of its unmanaged registration"],
            RunnerLiveness::Online,
        )
    }
}

async fn fits_of(text: &str, brokers: &[&str], judge: Judge) -> Vec<String> {
    let (client, _) = fake_hub(brokers, judge).await;
    let list = hub_fits(&client, &parse_profiles(text).unwrap(), &Shape::default())
        .await
        .unwrap();
    compact_fit_lines(&list)
}

#[tokio::test]
async fn the_compact_report_is_one_line_per_profile_with_the_runners_that_fit() {
    let two = format!("{UNIT}{SHIP}");
    assert_eq!(
        fits_of(&two, &["home", "vps"], two_brokers()).await,
        vec![
            "ship    fits: home/r1, vps/vps (offline) (1 does not); zones local, shared",
            "unit    fits: home/r1, vps/vps (offline) (1 does not); zones local, shared",
        ]
    );
    let one: Judge = Box::new(|_, _| vec![fit("ci", &[], RunnerLiveness::Online), slot("hook")]);
    assert_eq!(
        fits_of(UNIT, &["home"], one).await,
        vec!["unit    fits: ci; zones local, shared"]
    );
}

#[tokio::test]
async fn a_profile_that_fits_nowhere_gives_one_reason_line_per_runner() {
    let judge: Judge = Box::new(|_, _| {
        vec![
            fit(
                "ci",
                &["tag windows is not declared", "adb not found"],
                RunnerLiveness::Online,
            ),
            slot("hook"),
        ]
    });
    assert_eq!(
        fits_of(UNIT, &["home", "vps"], judge).await,
        vec![
            "unit    fits NOWHERE; zones local, shared",
            "    home/ci: tag windows is not declared; adb not found",
            "    vps/ci: tag windows is not declared; adb not found",
        ]
    );
}

#[tokio::test]
async fn the_full_report_leaves_unmanaged_registrations_out() {
    let (client, _) = fake_hub(
        &["home"],
        Box::new(|_, _| vec![fit("ci", &[], RunnerLiveness::Online), slot("hook")]),
    )
    .await;
    let list = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &Shape::default())
        .await
        .unwrap();
    let text = fit_lines(&list).join("\n");
    assert!(text.contains("ci (online): fits"), "{text}");
    assert!(!text.contains("hook"), "{text}");
}

#[test]
fn a_verdict_of_an_older_broker_is_not_of_an_unmanaged_registration() {
    let fit: RunnerFit =
        serde_json::from_str(r#"{"runner":"ci","fits":true,"state":"online"}"#).unwrap();
    assert!(!fit.unmanaged);
}

#[test]
fn the_compact_secrets_report_keeps_each_finding_once_with_its_profiles() {
    let problem = |profile: &str, level: &'static str, message: &str| Problem {
        profile: profile.into(),
        check: "secrets",
        level,
        message: message.into(),
    };
    let lines = vec![
        "profile a".to_string(),
        "    policy: not checked, policy.toml is not readable here (ask the machine owner)".into(),
    ];
    assert_eq!(
        compact_secret_lines(
            &lines,
            &[
                problem("a", "error", "secret x: missing"),
                problem("b", "error", "secret x: missing"),
                problem("b", "warning", "secret y: missing"),
            ]
        ),
        vec![
            "secrets: policy: not checked, policy.toml is not readable here (ask the machine owner)",
            "error: profile a, b: secret x: missing",
            "warning: profile b: secret y: missing",
        ]
    );
    assert_eq!(
        compact_secret_lines(&["profile a".to_string()], &[]),
        vec!["secrets: no problems found"]
    );
    let none = vec!["no profile asks for a secret".to_string()];
    assert_eq!(compact_secret_lines(&none, &[]), none);
}

#[test]
fn without_a_name_or_verbose_a_profile_takes_one_line_and_no_secret_details() {
    let dir = crate::common::TempDir::new("compact");
    let file = dir.path().join("profiles.toml");
    std::fs::write(
        &file,
        UNIT.replace("cpu = 1\n", "cpu = 1\nsecrets = [\"registry_cred\"]\n"),
    )
    .unwrap();
    let check = |extra: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_localrunner"))
            .args(["profile", "check", "--file"])
            .arg(&file)
            .args(extra)
            .env("LOCALRUNNER_STATE_DIR", dir.path().join("state"))
            .output()
            .expect("the binary runs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let short = check(&[]);
    assert!(
        short.contains("profile unit: no platforms, timeout 60 s"),
        "{short}"
    );
    assert!(
        !short.contains("resources:") && !short.contains("as the variable"),
        "{short}"
    );
    for full in [check(&["--verbose"]), check(&["unit"])] {
        assert!(
            full.contains("resources:") && full.contains("as the variable REGISTRY_CRED"),
            "{full}"
        );
    }
}

#[tokio::test]
async fn profile_check_json_does_not_say_which_verdicts_are_of_unmanaged_registrations() {
    let (client, _) = fake_hub(&["home"], Box::new(|_, _| vec![slot("hook")])).await;
    let list = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &Shape::default())
        .await
        .unwrap();
    let v = serde_json::to_value(&list).unwrap();
    let verdict = &v[0]["brokers"][0]["fits"][0];
    assert_eq!(verdict["runner"], "hook");
    assert!(verdict.get("unmanaged").is_none(), "{verdict}");
}

#[tokio::test]
async fn each_profile_gets_only_the_arguments_it_declares() {
    let text = "[profile.ship]\nzones = [\"local\"]\ncommand = \"make {what}\"\ntimeout_s = 60\nmem_mb = 1\ncpu = 1\n[profile.ship.args.what]\n[profile.unit]\nzones = [\"local\"]\ncommand = \"make\"\ntimeout_s = 60\nmem_mb = 1\ncpu = 1\n";
    let profiles = parse_profiles(text).unwrap();
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let shape = Shape {
        args: vec![("what".into(), "all".into())],
        ..Shape::default()
    };
    let found = hub_fits(&client, &profiles, &shape).await.unwrap();
    assert!(found.iter().all(|p| p.error.is_none()), "{found:?}");
    let sent: Vec<usize> = seen
        .lock()
        .unwrap()
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(CliRead {
                request: ReadRequest::Fits { needs },
                ..
            }) => Some(needs.args.len()),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [1, 0]);
    let typo = Shape {
        args: vec![("whta".into(), "all".into())],
        ..Shape::default()
    };
    let found = hub_fits(&client, &profiles, &typo).await.unwrap();
    assert!(
        found
            .iter()
            .all(|p| p.error.as_deref().is_some_and(|e| e.contains("whta"))),
        "{found:?}"
    );
}

#[tokio::test]
async fn an_argument_only_a_broken_profile_declares_is_passed_to_no_other() {
    let (client, _) = fake_hub(&["home"], two_brokers()).await;
    let shape = Shape {
        args: vec![("mode".into(), "fail".into())],
        declared: ["mode".to_string()].into(),
        ..Shape::default()
    };
    let found = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &shape)
        .await
        .unwrap();
    assert!(found[0].error.is_none(), "{found:?}");
}

#[test]
fn an_exclusive_directory_is_shown_in_the_text_and_in_the_json() {
    let text = "[profile.t]\nzones = [\"local\"]\ncommand = \"true\"\ntimeout_s = 5\n";
    let of = |text: &str| {
        let summary = summarize(&parse_profiles(text).unwrap()[0]);
        serde_json::to_value(summary).unwrap()["exclusive_dir"].clone()
    };
    assert_eq!(of(text), serde_json::json!(false));
    assert!(lines(text).contains(&"  resources: zones local".to_string()));
    let text = format!("{text}exclusive_dir = true\n");
    assert_eq!(of(&text), serde_json::json!(true));
    let l = lines(&text);
    assert!(
        l.contains(&"  resources: one order per directory at a time, zones local".to_string()),
        "{l:?}"
    );
}

#[tokio::test]
async fn profile_list_waits_for_a_slow_broker_and_names_it() {
    let (release, held) = watch::channel(false);
    let (client, _) = fake_hub_held(held, &["home"], two_brokers()).await;
    let file = parse_profile_file(UNIT).unwrap();
    let mut listed = rows(&file, None);
    let awaited = Arc::new(Mutex::new(Vec::new()));
    let log = awaited.clone();
    let naming = move |broker: &str| {
        log.lock().unwrap().push(broker.to_string());
        let _ = release.send(true);
        Step::default()
    };
    judge(Ok(&client), &file.profiles, &mut listed, &naming).await;
    let fits = listed[0].fits.as_ref().expect("judged");
    assert_eq!(fits.ok, Some(true), "{:?}", fits.reason);
    assert_eq!(*awaited.lock().unwrap(), ["home"]);
}

#[tokio::test]
async fn profile_list_finds_the_runners_of_a_profile_with_a_required_argument() {
    let text = "[profile.ship]\nzones = [\"local\"]\ncommand = \"make {what}\"\ntimeout_s = 60\nmem_mb = 1\ncpu = 1\n[profile.ship.args.what]\n";
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let file = parse_profile_file(text).unwrap();
    let mut listed = rows(&file, None);
    judge(Ok(&client), &file.profiles, &mut listed, &|_| {
        Step::default()
    })
    .await;
    let fits = listed[0].fits.as_ref().expect("judged");
    assert_eq!(fits.ok, Some(true), "{:?}", fits.reason);
    assert_eq!(fits.runners, ["home/r1"]);
    let commands = seen.lock().unwrap().iter().find_map(|r| match r {
        CliRequest::Read(CliRead {
            request: ReadRequest::Fits { needs },
            ..
        }) => Some(needs.requirements.commands.len()),
        _ => None,
    });
    assert_eq!(
        commands,
        Some(0),
        "a command without its argument is not known"
    );
}

const NEEDS_REF: &str = "[profile.fetch]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"git fetch {ref}\"\ntimeout_s = 60\nmem_mb = 512\ncpu = 1\n[profile.fetch.args.ref]\npattern = \"[a-z]+\"\n";

#[tokio::test]
async fn profile_check_judges_the_runners_without_the_value_of_a_required_argument() {
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let list = hub_fits(
        &client,
        &parse_profiles(NEEDS_REF).unwrap(),
        &Shape {
            zones: Some([Zone::Local].into()),
            ..Shape::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(list[0].error, None, "{list:?}");
    assert!(list[0].brokers.is_some(), "{list:?}");
    let asked = seen.lock().unwrap().iter().find_map(|r| match r {
        CliRequest::Read(CliRead {
            request: ReadRequest::Fits { needs },
            ..
        }) => Some(needs.requirements.clone()),
        _ => None,
    });
    let asked = asked.expect("the hub was asked");
    assert_eq!(asked.zones, Some([Zone::Local].into()));
    assert!(asked.commands.is_empty(), "{asked:?}");
}

#[tokio::test]
async fn profile_check_still_validates_a_given_value_and_an_unknown_argument() {
    let profiles = parse_profiles(NEEDS_REF).unwrap();
    for (name, value, said) in [
        ("ref", "NOT-ALLOWED", "does not match"),
        ("reff", "main", "unknown argument"),
    ] {
        let (client, _) = fake_hub(&["home"], two_brokers()).await;
        let shape = Shape {
            args: vec![(name.into(), value.into())],
            ..Shape::default()
        };
        let list = hub_fits(&client, &profiles, &shape).await.unwrap();
        let error = list[0].error.clone().unwrap_or_default();
        assert!(error.contains(said), "{list:?}");
    }
}

const SEVERAL: &str = "[profile.multi]\nzones = [\"local\", \"shared\", \"lan\", \"remote\"]\ncommand = \"true\"\ntimeout_s = 5\nmem_mb = 512\ncpu = 1\nplatforms = [\"linux\", \"macos\"]\n";

#[tokio::test]
async fn profile_check_judges_every_platform_of_a_profile_as_the_runners_tab_does() {
    let judge: Judge = Box::new(|_, req| {
        let on = req.platform.clone().unwrap_or_default();
        let only = |runner: &str, platform: &str| {
            let other = format!("platform {on} is not of this runner");
            let reasons: Vec<&str> = match on == platform {
                true => vec![],
                false => vec!["adb not found", &other],
            };
            fit(runner, &reasons, RunnerLiveness::Online)
        };
        vec![
            only("lin", "linux"),
            only("mac", "macos"),
            only("win", "windows"),
        ]
    });
    let (client, _) = fake_hub(&["home"], judge).await;
    let list = hub_fits(
        &client,
        &parse_profiles(SEVERAL).unwrap(),
        &Shape::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        fit_lines(&list),
        vec![
            "profile multi on the runners of the hub, as they are now:",
            "  broker home:",
            "    lin (online): fits",
            "    mac (online): fits",
            "    win (online): does not fit",
            "      adb not found",
            "      on linux: platform linux is not of this runner",
            "      on macos: platform macos is not of this runner",
        ]
    );
}

#[tokio::test]
async fn the_fit_lines_of_a_scaled_profile_show_the_values_of_each_runner() {
    let judge: Judge = Box::new(|_, _| {
        let scaled = |runner: &str, speed: u32, timeout_s: u64, reasons: &[&str]| RunnerFit {
            speed_milli: Some(speed),
            timeout_s: Some(timeout_s),
            cpu: Some(4),
            ..fit(runner, reasons, RunnerLiveness::Online)
        };
        vec![
            scaled("r1", 500, 1000, &[]),
            scaled(
                "r2",
                100,
                4200,
                &["the timeout ceiling is 3600 s, 4200 needed (speed 0.10)"],
            ),
        ]
    });
    let (client, _) = fake_hub(&["home"], judge).await;
    let list = hub_fits(&client, &parse_profiles(UNIT).unwrap(), &Shape::default())
        .await
        .unwrap();
    let full = fit_lines(&list).join("\n");
    assert!(
        full.contains("r1 (online): fits, speed 0.50, timeout 1000 s, cpu 4"),
        "{full}"
    );
    assert!(
        full.contains("r2 (online): does not fit, speed 0.10, timeout 4200 s, cpu 4"),
        "{full}"
    );
    let compact = compact_fit_lines(&list).join("\n");
    assert!(
        compact.contains("fits: r1 (speed 0.50, timeout 1000 s, cpu 4) (1 does not)"),
        "{compact}"
    );
}

#[tokio::test]
async fn a_formula_of_the_hub_goes_with_the_question_about_the_runners() {
    let (client, seen) = fake_hub(&["home"], two_brokers()).await;
    let profiles = parse_profiles(UNIT).unwrap();
    let shape = Shape {
        formulas: profiles
            .iter()
            .map(|p| {
                let values = lr_core::ResourceLayer {
                    timeout_s: Some(lr_core::Amount::Formula("30 / speed".into())),
                    ..Default::default()
                };
                (p.name.clone(), values)
            })
            .collect(),
        ..Shape::default()
    };
    hub_fits(&client, &profiles, &shape).await.unwrap();
    let asked = seen.lock().unwrap();
    let formulas: Vec<_> = asked
        .iter()
        .filter_map(|r| match r {
            CliRequest::Read(CliRead {
                request: ReadRequest::Fits { needs },
                ..
            }) => needs.requirements.scaling.as_ref()?.timeout.clone(),
            _ => None,
        })
        .collect();
    assert!(!formulas.is_empty() && formulas.iter().all(|f| f == "30 / speed"));
}
