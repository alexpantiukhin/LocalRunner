//! The broker's local endpoint as a job hook, `status` and `runners` use it: dialed the way the
//! hub dials it and opened with a slot-only `hello` without capabilities, so it needs no running
//! hub and never takes over the routing of the user's hub. The OS user must be the owner of the
//! broker or listed in `[[local_user]]` of its policy, otherwise the broker refuses the `hello`.

use crate::paths::Layout;
use lr_abstractions::{Dialer, Frame, Transport};
use lr_net::IpcDialer;
use lr_proto::{
    receive, BrokerToHub, Hello, HubToBroker, PeerKind, ProtocolError, ProtocolErrorCode, ReadCall,
    ReadReply, ReadRequest, Received, PROTOCOL_VERSION,
};

const HOOK_NAME: &str = "hook";
const SLOT_ONLY_REFUSAL: &str = "a slot-only connection serves only";

fn refused_read(e: ProtocolError) -> String {
    match e.code == ProtocolErrorCode::Unauthorized && e.message.starts_with(SLOT_ONLY_REFUSAL) {
        true => "the running broker is older than this localrunner: restart the broker to apply the upgrade".into(),
        false => e.message,
    }
}

/// An open connection to the broker's local endpoint, past the broker's `welcome`.
pub struct BrokerLink {
    t: Box<dyn Transport>,
}

/// Dials the broker's local endpoint of `layout` and says a slot-only `hello`; the error names
/// the address, the broker's refusal or a missing answer.
pub async fn open(layout: &Layout) -> Result<BrokerLink, String> {
    let server = crate::os_service::broker_servers()?;
    let address = layout.broker_ipc();
    let t = IpcDialer::new(server)
        .dial(&address, None)
        .await
        .map_err(|e| format!("{address}: {e}"))?;
    let mut link = BrokerLink { t };
    let hello = HubToBroker::Hello(Hello {
        version: PROTOCOL_VERSION,
        name: HOOK_NAME.into(),
        capabilities: None,
        slot_only: true,
    });
    let answer = match link.send(&hello).await {
        Ok(()) => tokio::time::timeout(crate::ipc_client::OPEN_TIMEOUT, link.recv())
            .await
            .unwrap_or_else(|_| Err("the broker did not answer the hello in time".into())),
        Err(e) => Err(e),
    };
    let refusal = match answer {
        Ok(BrokerToHub::Welcome(_)) => return Ok(link),
        Ok(BrokerToHub::Error(e)) => format!("the broker refused the connection: {}", e.message),
        Ok(other) => format!("the broker answered the hello with {other:?}"),
        Err(e) => e,
    };
    link.close().await;
    Err(refusal)
}

impl BrokerLink {
    /// Sends one message.
    pub async fn send(&mut self, msg: &HubToBroker) -> Result<(), String> {
        let frame = Frame::json(msg).map_err(|e| e.to_string())?;
        self.t.send(frame).await.map_err(|e| e.to_string())
    }

    /// The next message of the broker; messages of an unknown newer type are skipped.
    pub async fn recv(&mut self) -> Result<BrokerToHub, String> {
        loop {
            let frame = self.t.recv().await.map_err(|e| e.to_string())?;
            match receive::<BrokerToHub>(frame.as_bytes(), PeerKind::Ipc) {
                Ok(Received::Message(m)) => return Ok(m),
                Ok(Received::Ignored(_)) => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
    }

    /// Asks the broker for `request`; it serves `Status` and `Runners` on this connection.
    pub async fn read(&mut self, request: ReadRequest) -> Result<ReadReply, String> {
        self.send(&HubToBroker::Read(ReadCall { req: 1, request }))
            .await?;
        let wait = async {
            loop {
                match self.recv().await? {
                    BrokerToHub::ReadReply(a) => return Ok(a.reply),
                    BrokerToHub::Error(e) => return Err(refused_read(e)),
                    _ => continue,
                }
            }
        };
        tokio::time::timeout(crate::ipc_client::OPEN_TIMEOUT, wait)
            .await
            .unwrap_or_else(|_| Err("the broker did not answer in time".into()))
    }

    /// Closes the connection.
    pub async fn close(self) {
        self.t.close().await;
    }
}
