use super::conn::{ConnId, Lane, Out};
use super::{Engine, BACKLOG_MAX_FRAMES, REPLAY_WINDOW};
use lr_abstractions::{Frame, Level, Record, Role};
use lr_proto::{split_text, BrokerToHub, ProtocolError, ProtocolErrorCode, CHUNK_TEXT_LIMIT};
use serde::Serialize;
use std::sync::atomic::Ordering;
use tokio::sync::mpsc::error::TrySendError;

const LOG_FRAME_TEXT: usize = 8 * 1024;
const LOG_READ_FRAMES: usize = 512;

/// Cuts log text into the pieces of single frames, small enough that an answer to a query does
/// not wait long behind the one that is being written. A text of more than
/// `LOG_READ_FRAMES` such pieces is cut into larger ones, because a hub drops a log read that
/// has 1024 frames it did not pass on yet.
pub(crate) fn log_pieces(text: &str) -> Vec<&str> {
    let size = text.len().div_ceil(LOG_READ_FRAMES);
    split_text(text, size.clamp(LOG_FRAME_TEXT, CHUNK_TEXT_LIMIT))
}

impl Engine {
    pub(crate) fn diag(&self, level: Level, message: &str, fields: &[(&str, &str)]) {
        let mut record = Record::new(self.now(), level, Role::Broker, "engine", message);
        for (name, value) in fields {
            record = record.field(name, value);
        }
        self.log.write(&record);
    }

    pub(crate) fn send<M: Serialize>(&self, conn: ConnId, msg: &M) {
        if let Ok(frame) = Frame::json(msg) {
            self.send_frame(conn, frame);
        }
    }

    /// Sends the answer to a query of a hub ahead of the job output that waits on the connection.
    pub(crate) fn answer(&self, conn: ConnId, msg: &BrokerToHub) {
        if let Ok(frame) = Frame::json(msg) {
            self.push(conn, Lane::Urgent, Out::Frame(frame));
        }
    }

    pub(crate) fn send_frame(&self, conn: ConnId, frame: Frame) {
        self.push(conn, Lane::Ordered, Out::Frame(frame));
    }

    pub(crate) fn close(&self, conn: ConnId) {
        self.push(conn, Lane::Ordered, Out::Close);
    }

    fn push(&self, conn: ConnId, lane: Lane, out: Out) {
        let Some(c) = self.conns.get(&conn) else {
            return;
        };
        if *c.outlet.kill.borrow() {
            return;
        }
        if let Err(TrySendError::Full(_)) = c.outlet.push(lane, out) {
            self.slow(conn, "its outgoing queue is full");
        }
    }

    fn slow(&self, conn: ConnId, why: &str) {
        let Some(c) = self.conns.get(&conn) else {
            return;
        };
        let _ = c.outlet.kill.send(true);
        let total = self.slow_peers.fetch_add(1, Ordering::Relaxed) + 1;
        self.diag(
            Level::Warn,
            &format!("slow peer disconnected: {why}"),
            &[
                ("conn", &conn.to_string()),
                ("peer", &format!("{:?}", c.peer.endpoint)),
                ("slow_peers_total", &total.to_string()),
            ],
        );
    }

    pub(crate) fn send_ordered(&mut self, conn: ConnId, frames: impl IntoIterator<Item = Frame>) {
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        c.backlog.extend(frames);
        if c.backlog.len() > BACKLOG_MAX_FRAMES {
            c.backlog.clear();
            return self.slow(conn, "its replay backlog is full");
        }
        self.pump(conn);
    }

    pub(crate) fn pump(&mut self, conn: ConnId) {
        let Some(c) = self.conns.get_mut(&conn) else {
            return;
        };
        if *c.outlet.kill.borrow() {
            c.backlog.clear();
            return;
        }
        if !c.backlog.is_empty() {
            c.outlet.drain.store(true, Ordering::SeqCst);
        }
        while c.outlet.queued() < REPLAY_WINDOW {
            let Some(frame) = c.backlog.pop_front() else {
                break;
            };
            if let Err(e) = c.outlet.push(Lane::Ordered, Out::Frame(frame)) {
                if let TrySendError::Full(Out::Frame(f)) = e {
                    c.backlog.push_front(f);
                }
                break;
            }
        }
        if !c.backlog.is_empty() {
            c.outlet.drain.store(true, Ordering::SeqCst);
        }
    }

    pub(crate) fn error(&self, conn: ConnId, code: ProtocolErrorCode, message: String) {
        self.send(
            conn,
            &BrokerToHub::Error(ProtocolError {
                code,
                message,
                supported: None,
            }),
        );
    }

    pub(crate) fn refuse(&self, conn: ConnId, code: ProtocolErrorCode, message: String) {
        self.note_refused(conn, code);
        self.error(conn, code, message);
        self.close(conn);
    }
}
