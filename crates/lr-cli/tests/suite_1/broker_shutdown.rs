use crate::common::hub_events::HANG;
use crate::common::TempDir;
use async_trait::async_trait;
use lr_abstractions::fakes::ManualClock;
use lr_abstractions::{Frame, Listener, Peer, PeerAccess, Transport, TransportError};
use lr_cli::admin::{serve, AdminApi};
use lr_cli::broker_admin::SERVICE_STAYS;
use lr_cli::commands::admin_cmd::simple;
use lr_cli::ipc_client::IpcClient;
use lr_cli::paths::Layout;
use lr_cli::roles::start_broker;
use lr_core::{Endpoint, Timestamp};
use lr_net::{IpcAccess, IpcListener};
use lr_proto::{AdminReply, AdminRequest, IpcChannel, IpcOpen, PROTOCOL_VERSION};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

fn layout(dir: &TempDir) -> Layout {
    let root = dir.path().join("state");
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let user = lr_net::current_os_user().unwrap();
    let policy = format!("[listen]\naddress = []\n\n[[local_user]]\nname = {user:?}\n");
    std::fs::write(config.join("policy.toml"), policy).unwrap();
    Layout::new(root, config)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_shutdown_stops_a_broker_that_is_not_a_service() {
    let dir = TempDir::new("shutdown");
    let layout = layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    assert_eq!(
        simple(&layout, AdminRequest::Shutdown { source: None }).await,
        Ok(0)
    );
    tokio::time::timeout(Duration::from_secs(10), broker.wait())
        .await
        .expect("the broker stops after shutdown");
    assert!(
        simple(&layout, AdminRequest::ClientList).await.is_err(),
        "the admin channel is gone"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_service_managed_broker_answers_shutdown_with_a_warning_and_keeps_running() {
    let dir = TempDir::new("shutdown-service");
    let layout = layout(&dir);
    let mut parts = lr_cli::build::broker(&layout, false)
        .await
        .expect("broker parts");
    Arc::get_mut(&mut parts.admin)
        .expect("the only reference")
        .service = true;
    let peer = Peer {
        endpoint: Endpoint::Ipc {
            os_user: lr_net::current_os_user().unwrap(),
        },
        key: None,
        access: PeerAccess::Local,
    };
    let stop = parts.admin.stop.clone();
    let reply = parts
        .admin
        .handle(&peer, AdminRequest::Shutdown { source: None })
        .await;
    assert_eq!(
        reply,
        AdminReply::Ok {
            warnings: vec![SERVICE_STAYS.to_string()]
        }
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), stop.notified())
            .await
            .is_err(),
        "a service-managed broker is not stopped by shutdown"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logging_reload_through_the_cli_applies_a_valid_file_and_refuses_a_broken_one() {
    let dir = TempDir::new("logging-reload");
    let layout = layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let file = layout.config_file("logging.toml");
    assert_eq!(simple(&layout, AdminRequest::LoggingReload).await, Ok(0));
    std::fs::write(&file, "level = = broken\n").unwrap();
    assert_eq!(simple(&layout, AdminRequest::LoggingReload).await, Ok(1));
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert_eq!(simple(&layout, AdminRequest::LoggingReload).await, Ok(1));
    std::fs::remove_dir(&file).unwrap();
    assert_eq!(simple(&layout, AdminRequest::LoggingReload).await, Ok(0));
    broker.stop();
}

async fn admin_client(layout: &Layout) -> IpcClient {
    let client = IpcClient::connect_broker_admin(&layout.admin_ipc())
        .await
        .expect("admin channel");
    assert!(ask(&client).await.is_ok(), "the connection is served");
    client
}

async fn ask(client: &IpcClient) -> Result<AdminReply, String> {
    client.call(&AdminRequest::ClientList).await
}

struct HeldReload {
    asked: Notify,
    go: Notify,
}

#[async_trait]
impl AdminApi for HeldReload {
    async fn handle(&self, _peer: &Peer, req: AdminRequest) -> AdminReply {
        if req == AdminRequest::PolicyReload {
            self.asked.notify_one();
            self.go.notified().await;
        }
        AdminReply::Ok {
            warnings: Vec::new(),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_admin_channel_sends_the_reply_in_flight_and_closes_its_connections() {
    let dir = TempDir::new("admin-close");
    let layout = layout(&dir);
    std::fs::create_dir_all(&layout.root).unwrap();
    layout.prepare_ipc().unwrap();
    let listener = Arc::new(
        IpcListener::bind(&layout.admin_ipc(), IpcAccess::OwnerOnly)
            .await
            .unwrap(),
    );
    let api = Arc::new(HeldReload {
        asked: Notify::new(),
        go: Notify::new(),
    });
    let clock = Arc::new(ManualClock::new(Timestamp(1)));
    let server = tokio::spawn(serve(listener.clone(), api.clone(), clock));
    let idle = admin_client(&layout).await;
    let busy = admin_client(&layout).await;
    let in_flight = tokio::spawn(async move {
        busy.call::<_, AdminReply>(&AdminRequest::PolicyReload)
            .await
    });
    api.asked.notified().await;
    listener.closed().await;
    api.go.notify_one();
    assert_eq!(
        in_flight.await.unwrap(),
        Ok(AdminReply::Ok {
            warnings: Vec::new()
        })
    );
    tokio::time::timeout(HANG, server)
        .await
        .expect("serve ends")
        .unwrap();
    assert!(ask(&idle).await.is_err(), "the idle connection is closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broker_stops_while_an_admin_client_stays_connected() {
    let dir = TempDir::new("stop-connected");
    let layout = layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let idle = admin_client(&layout).await;
    tokio::time::timeout(HANG, broker.stopped())
        .await
        .expect("the connected client does not hold the broker");
    assert!(!layout.root.join("broker.db-wal").exists());
    assert!(ask(&idle).await.is_err(), "the connection is closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn admin_shutdown_answers_and_closes_the_other_admin_connections() {
    let dir = TempDir::new("shutdown-connected");
    let layout = layout(&dir);
    let broker = start_broker(&layout, false).await.expect("broker starts");
    let idle = admin_client(&layout).await;
    let waiting = tokio::spawn(broker.wait());
    assert_eq!(
        simple(&layout, AdminRequest::Shutdown { source: None }).await,
        Ok(0)
    );
    tokio::time::timeout(HANG, waiting)
        .await
        .expect("the broker stops after shutdown")
        .unwrap();
    assert!(ask(&idle).await.is_err(), "the connection is closed");
}

struct NeverReads {
    peer: Peer,
    requests: Mutex<Vec<Frame>>,
    sent: AtomicUsize,
    blocked: Arc<Notify>,
}

#[async_trait]
impl Transport for NeverReads {
    fn peer(&self) -> &Peer {
        &self.peer
    }

    async fn send(&self, _frame: Frame) -> Result<(), TransportError> {
        if self.sent.fetch_add(1, Ordering::SeqCst) > 0 {
            self.blocked.notify_one();
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn recv(&self) -> Result<Frame, TransportError> {
        let next = self.requests.lock().unwrap().pop();
        match next {
            Some(frame) => Ok(frame),
            None => std::future::pending().await,
        }
    }

    async fn close(&self) {
        std::future::pending::<()>().await;
    }
}

struct OneConnection {
    connection: Mutex<Option<NeverReads>>,
    closed: Notify,
}

#[async_trait]
impl Listener for OneConnection {
    async fn accept(&self) -> Result<Box<dyn Transport>, TransportError> {
        let first = self.connection.lock().unwrap().take();
        match first {
            Some(t) => Ok(Box::new(t)),
            None => {
                self.closed.notified().await;
                Err(TransportError::Closed)
            }
        }
    }
}

#[tokio::test]
async fn a_client_that_never_reads_is_cut_after_the_time_to_finish() {
    let hello = IpcOpen::Hello {
        version: PROTOCOL_VERSION,
        channel: IpcChannel::Admin,
    };
    let request = Frame::json(&AdminRequest::ClientList).unwrap();
    let blocked = Arc::new(Notify::new());
    let listener = Arc::new(OneConnection {
        connection: Mutex::new(Some(NeverReads {
            peer: Peer {
                endpoint: Endpoint::Ipc {
                    os_user: "owner".into(),
                },
                key: None,
                access: PeerAccess::Local,
            },
            requests: Mutex::new(vec![request, Frame::json(&hello).unwrap()]),
            sent: AtomicUsize::new(0),
            blocked: blocked.clone(),
        })),
        closed: Notify::new(),
    });
    let api = Arc::new(HeldReload {
        asked: Notify::new(),
        go: Notify::new(),
    });
    let clock = Arc::new(ManualClock::new(Timestamp(1)));
    let server = tokio::spawn(serve(listener.clone(), api.clone(), clock.clone()));
    blocked.notified().await;
    listener.closed.notify_one();
    clock.wait_for_sleepers(1).await;
    clock.advance(Duration::from_millis(4999));
    tokio::task::yield_now().await;
    assert!(!server.is_finished(), "the reply still has time");
    clock.advance(Duration::from_millis(1));
    server.await.unwrap();
    assert_eq!(Arc::strong_count(&api), 1, "the connection was dropped");
}
