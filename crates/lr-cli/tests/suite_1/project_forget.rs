use crate::common::TempDir;
use lr_abstractions::fakes::{channel_pair, ManualClock};
use lr_abstractions::{Frame, Peer, PeerAccess, Transport};
use lr_cli::commands::confirm::Console;
use lr_cli::ipc_client::IpcClient;
use lr_cli::layer_store;
use lr_cli::paths::Layout;
use lr_cli::project_forget::{by_folder_name, forget, forget_asked};
use lr_core::{Endpoint, SeenProject, Timestamp};
use lr_proto::{CliReply, CliRequest, IpcChannel, IpcOpenReply, PROTOCOL_VERSION};
use std::sync::{Arc, Mutex};

type Forgotten = Arc<Mutex<Vec<String>>>;

/// A hub that has seen `o/r`; an `old` one skips `ForgetProject` without an answer, as a
/// released hub does with a request it does not know.
async fn fake_hub(old: bool) -> (IpcClient, Forgotten) {
    hub_that(old, || ()).await
}

/// [`fake_hub`] that calls `forgets` before it answers `ForgetProject`.
async fn hub_that(old: bool, forgets: impl Fn() + Send + Sync + 'static) -> (IpcClient, Forgotten) {
    let peer = || Peer {
        endpoint: Endpoint::Ipc {
            os_user: "alex".into(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let clock = Arc::new(ManualClock::new(Timestamp(0)));
    let (cli, hub) = channel_pair(clock, peer(), peer());
    let forgotten = Forgotten::default();
    let log = forgotten.clone();
    tokio::spawn(async move {
        let _hello = hub.recv().await.expect("hello");
        let ready = IpcOpenReply::Ready {
            version: PROTOCOL_VERSION,
        };
        hub.send(Frame::json(&ready).unwrap()).await.unwrap();
        while let Ok(frame) = hub.recv().await {
            let reply = match lr_proto::decode(frame.as_bytes()).unwrap() {
                CliRequest::Projects => CliReply::Projects {
                    projects: [
                        "o/r",
                        &folder("a/demo"),
                        &folder("a/twin"),
                        &folder("b/twin"),
                    ]
                    .into_iter()
                    .map(|project| SeenProject {
                        project: project.into(),
                        root: "/r".into(),
                        seen_at: Timestamp(1),
                    })
                    .collect(),
                },
                CliRequest::Brokers => CliReply::Brokers {
                    brokers: Vec::new(),
                },
                CliRequest::ForgetProject { .. } if old => continue,
                CliRequest::ForgetProject { project } => {
                    forgets();
                    log.lock().unwrap().push(project);
                    CliReply::Forgotten
                }
                other => panic!("asked {other:?}"),
            };
            if hub.send(Frame::json(&reply).unwrap()).await.is_err() {
                return;
            }
        }
    });
    let client = IpcClient::open(Box::new(cli), IpcChannel::Cli)
        .await
        .expect("the fake hub opens the channel");
    (client, forgotten)
}

/// An installation whose hub policy moves the values of the hub to another folder, with values
/// for `o/r`.
fn installation(dir: &TempDir) -> Layout {
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let values = dir.path().join("values");
    std::fs::create_dir_all(&layout.config).unwrap();
    std::fs::create_dir_all(&values).unwrap();
    std::fs::write(
        layout.config_file("hub-policy.toml"),
        format!("profiles_dir = '{}'\n", values.display()),
    )
    .unwrap();
    std::fs::write(
        values.join("mine.toml"),
        "project = \"o/r\"\n[profile.build]\nmem_mb = 4096\n",
    )
    .unwrap();
    layout
}

fn value_files(layout: &Layout) -> usize {
    let dir = layer_store::profiles_dir(layout).unwrap();
    layer_store::files(&dir).unwrap().len()
}

async fn asked(
    layout: &Layout,
    client: &IpcClient,
    project: &str,
    typed: Option<&str>,
    yes: bool,
) -> (Result<i32, String>, String) {
    let mut input = typed.unwrap_or_default().as_bytes();
    let mut out = Vec::new();
    let mut console = Console {
        terminal: typed.is_some(),
        input: &mut input,
        out: &mut out,
    };
    let names = [project.to_string()];
    let done = forget_asked(layout, client, &names, yes, &mut console).await;
    (done, String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn the_confirmation_names_the_project_the_values_and_the_file_and_a_no_changes_nothing() {
    let dir = TempDir::new("forget-no");
    let layout = installation(&dir);
    let (client, forgotten) = fake_hub(false).await;
    let (done, out) = asked(&layout, &client, "o/r", Some("y\n"), false).await;
    assert_eq!(done, Ok(1), "{out}");
    for part in [
        "project o/r",
        "build (mem_mb 4096)",
        "mine.toml",
        "type yes",
        "aborted",
    ] {
        assert!(out.contains(part), "{part}: {out}");
    }
    let (done, _) = asked(&layout, &client, "o/r", None, false).await;
    let refusal = done.unwrap_err();
    for part in ["o/r", "build (mem_mb 4096)", "mine.toml", "--yes"] {
        assert!(refusal.contains(part), "{part}: {refusal}");
    }
    assert!(forgotten.lock().unwrap().is_empty());
    assert_eq!(value_files(&layout), 1);
}

#[tokio::test]
async fn a_yes_forgets_the_project_and_deletes_its_values() {
    let dir = TempDir::new("forget-yes");
    let layout = installation(&dir);
    let (client, forgotten) = fake_hub(false).await;
    let (done, out) = asked(&layout, &client, "o/r", Some("yes\n"), false).await;
    assert_eq!(done, Ok(0), "{out}");
    assert_eq!(*forgotten.lock().unwrap(), ["o/r"]);
    assert_eq!(value_files(&layout), 0);
}

#[tokio::test]
async fn an_older_hub_is_named_and_nothing_is_deleted() {
    let dir = TempDir::new("forget-old");
    let layout = installation(&dir);
    let (client, _) = fake_hub(true).await;
    let (done, _) = asked(&layout, &client, "o/r", None, true).await;
    let e = done.unwrap_err();
    assert!(e.contains("restart the hub"), "{e}");
    let e = forget(&layout, &client, "o/r").await.unwrap_err();
    assert!(e.contains("restart the hub"), "{e}");
    assert_eq!(value_files(&layout), 1);
}

#[tokio::test]
async fn values_that_cannot_be_removed_leave_the_project_whole_and_a_repeat_forgets_it() {
    let dir = TempDir::new("forget-stuck");
    let layout = installation(&dir);
    let values = dir.path().join("values");
    std::fs::write(values.join("a.toml"), "project = \"o/r\"\n").unwrap();
    let long = format!("{}.toml", "x".repeat(245));
    let stuck = values.join(&long);
    std::fs::write(&stuck, "project = \"o/r\"\n").unwrap();
    let (client, forgotten) = fake_hub(false).await;
    let e = forget(&layout, &client, "o/r").await.unwrap_err();
    assert!(e.contains(&long) && e.contains("nothing"), "{e}");
    assert!(forgotten.lock().unwrap().is_empty(), "the hub was asked");
    assert_eq!(value_files(&layout), 3);

    std::fs::rename(&stuck, values.join("x.toml")).unwrap();
    let held = forget(&layout, &client, "o/r").await.unwrap();
    assert_eq!(held.values, ["build (mem_mb 4096)"]);
    assert_eq!(*forgotten.lock().unwrap(), ["o/r"]);
    assert_eq!(value_files(&layout), 0);
    let left: Vec<_> = std::fs::read_dir(&values)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left, [".lock"]);
}

#[tokio::test]
async fn values_that_cannot_be_deleted_after_the_hub_forgot_are_an_error_and_a_repeat_deletes_them()
{
    let dir = TempDir::new("forget-undeleted");
    let layout = installation(&dir);
    let values = dir.path().join("values");
    std::fs::write(values.join("a.toml"), "project = \"o/r\"\n").unwrap();
    let stuck = values.join("mine.toml.forgotten");
    let (client, _) = hub_that(false, move || {
        std::fs::remove_file(&stuck).unwrap();
        std::fs::create_dir(&stuck).unwrap();
    })
    .await;
    let (done, out) = asked(&layout, &client, "o/r", None, true).await;
    let e = done.unwrap_err();
    let (gone, kept) = e.split_once("still in force: ").expect(&e);
    assert!(gone.contains("deleted: ") && gone.contains("a.toml"), "{e}");
    assert!(
        kept.contains("mine.toml") && !kept.contains("a.toml"),
        "{e}"
    );
    assert!(e.contains("repeat"), "{e}");
    assert!(!out.contains("is removed"), "{out}");

    std::fs::remove_dir(values.join("mine.toml")).unwrap();
    std::fs::write(values.join("mine.toml"), "project = \"o/r\"\n").unwrap();
    let (client, _) = fake_hub(false).await;
    let (done, out) = asked(&layout, &client, "o/r", None, true).await;
    assert_eq!(done, Ok(0), "{out}");
    assert_eq!(value_files(&layout), 0);
}

#[tokio::test]
async fn an_unknown_project_is_an_error() {
    let dir = TempDir::new("forget-unknown");
    let layout = installation(&dir);
    let (client, forgotten) = fake_hub(false).await;
    let (done, _) = asked(&layout, &client, "o/typo", None, true).await;
    assert_eq!(
        done,
        Err("the hub does not know project o/typo".to_string())
    );
    assert!(forgotten.lock().unwrap().is_empty());
}

fn folder(tail: &str) -> String {
    match cfg!(windows) {
        true => format!("C:\\work\\{}", tail.replace('/', "\\")),
        false => format!("/work/{tail}"),
    }
}

#[tokio::test]
async fn a_project_without_origin_is_forgotten_by_the_folder_name_history_prints() {
    let dir = TempDir::new("forget-folder");
    let layout = installation(&dir);
    let (client, forgotten) = fake_hub(false).await;
    let (done, out) = asked(&layout, &client, "demo", None, true).await;
    assert_eq!(done, Ok(0), "{out}");
    assert_eq!(*forgotten.lock().unwrap(), [folder("a/demo")]);
}

#[tokio::test]
async fn a_folder_name_of_several_projects_lists_them_and_forgets_none() {
    let dir = TempDir::new("forget-twins");
    let layout = installation(&dir);
    let (client, forgotten) = fake_hub(false).await;
    let (done, _) = asked(&layout, &client, "twin", None, true).await;
    let refusal = done.unwrap_err();
    for part in [folder("a/twin"), folder("b/twin")] {
        assert!(refusal.contains(&part), "{refusal}");
    }
    assert!(forgotten.lock().unwrap().is_empty());
}

#[test]
fn a_folder_name_names_a_project_only_when_one_folder_has_it() {
    let known = [
        folder("a/demo"),
        folder("a/twin"),
        folder("b/twin"),
        "o/r".to_string(),
    ];
    let find = |name: &str| by_folder_name(name, &known);
    assert_eq!(find("demo"), Ok(Some(folder("a/demo"))));
    assert_eq!(find("r"), Ok(None));
    assert_eq!(find("o/r"), Ok(None));
    assert!(find("twin").unwrap_err().contains(&folder("b/twin")));
}
