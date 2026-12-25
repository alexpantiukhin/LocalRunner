use crate::client::Held;
use crate::engine::{refusal, Shared};
use lr_abstractions::Frame;
use lr_proto::{
    split_text, BrokerToHub, CliReply, HubToBroker, LogChunk, ProtocolErrorCode, ReadCall,
    ReadRequest,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

const REPLY_TEXT: usize = 8 * 1024;

pub(crate) struct LogRead {
    pub(crate) broker: String,
    pub(crate) out: mpsc::Sender<Frame>,
    pub(crate) request: ReadRequest,
    pub(crate) follow: bool,
    pub(crate) wait: Duration,
}

enum Next {
    Msg(Option<Box<Held>>),
    Silent,
    Gone,
}

fn unavailable(text: String) -> CliReply {
    CliReply::Error(refusal(ProtocolErrorCode::Unavailable, text))
}

fn call(req: u64, request: ReadRequest) -> Option<Frame> {
    Frame::json(&HubToBroker::Read(ReadCall { req, request })).ok()
}

fn chunks(broker: &str, l: &LogChunk) -> Vec<CliReply> {
    let mut parts = split_text(&l.text, REPLY_TEXT);
    if parts.is_empty() {
        parts.push("");
    }
    let last = parts.len() - 1;
    parts
        .into_iter()
        .enumerate()
        .map(|(i, text)| CliReply::LogChunk {
            broker: broker.to_string(),
            text: text.to_string(),
            end: l.end && i == last,
        })
        .collect()
}

fn unfollow(s: &Shared, r: &LogRead, req: u64) {
    if !r.follow {
        return;
    }
    if let Some(f) = call(s.next_req(), ReadRequest::Unfollow { req }) {
        let _ = r.out.try_send(f);
    }
}

pub(crate) fn relay_log(s: Arc<Shared>, r: LogRead, reply: mpsc::Sender<CliReply>) {
    tokio::spawn(async move {
        let req = s.next_req();
        let mut rx = s.pending.stream(req, &r.broker);
        let sent = call(req, r.request.clone()).is_some_and(|f| r.out.try_send(f).is_ok());
        if !sent {
            s.pending.forget_stream(req, &r.broker);
            let _ = reply
                .send(unavailable(format!("broker {} did not answer", r.broker)))
                .await;
            return;
        }
        'relay: loop {
            let mut held = None;
            let next = tokio::select! {
                m = rx.recv() => Next::Msg(m.map(Box::new)),
                _ = s.clock.sleep(r.wait), if !r.follow => Next::Silent,
                _ = reply.closed() => Next::Gone,
            };
            let answers = match next {
                Next::Msg(Some(m)) => {
                    let Held { msg, room } = *m;
                    held = Some(room);
                    match msg {
                        BrokerToHub::LogChunk(l) => chunks(&r.broker, &l),
                        BrokerToHub::ReadReply(a) => vec![CliReply::Read {
                            broker: r.broker.clone(),
                            reply: a.reply,
                        }],
                        _ => continue,
                    }
                }
                Next::Msg(None) => {
                    unfollow(&s, &r, req);
                    vec![unavailable(format!(
                        "broker {} disconnected or the log fell behind",
                        r.broker
                    ))]
                }
                Next::Silent => {
                    vec![unavailable(format!("broker {} did not answer", r.broker))]
                }
                Next::Gone => {
                    unfollow(&s, &r, req);
                    break;
                }
            };
            for answer in answers {
                let last = !matches!(answer, CliReply::LogChunk { end: false, .. });
                if reply.send(answer).await.is_err() {
                    unfollow(&s, &r, req);
                    break 'relay;
                }
                if last {
                    break 'relay;
                }
            }
            drop(held);
        }
        s.pending.forget_stream(req, &r.broker);
    });
}
