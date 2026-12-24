use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::oneshot;

/// The line in which orders choose their brokers: one asks the brokers at a time, so each sees
/// what the ones before it left. The place in the line is taken by [`Turns::ticket`].
#[derive(Clone, Default)]
pub(crate) struct Turns(Arc<Mutex<Option<oneshot::Receiver<()>>>>);

/// The right to ask the brokers and to send the order chosen by their answers; it ends when dropped.
pub(crate) struct Turn {
    _ended: oneshot::Sender<()>,
}

/// A place in the line.
pub(crate) struct Ticket {
    before: Option<oneshot::Receiver<()>>,
    turn: Turn,
}

impl Turns {
    pub(crate) fn ticket(&self) -> Ticket {
        let (tx, rx) = oneshot::channel();
        let before = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(rx);
        Ticket {
            before,
            turn: Turn { _ended: tx },
        }
    }
}

impl Ticket {
    /// Returns when the turn before this one ended.
    pub(crate) async fn wait(self) -> Turn {
        if let Some(before) = self.before {
            let _ = before.await;
        }
        self.turn
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn turns_come_one_at_a_time_in_the_order_of_the_tickets() {
        let turns = Turns::default();
        let (first, second, third) = (turns.ticket(), turns.ticket(), turns.ticket());
        let (tx, mut came) = mpsc::unbounded_channel();
        for (n, ticket) in [(3, third), (2, second)] {
            let tx = tx.clone();
            tokio::spawn(async move {
                let turn = ticket.wait().await;
                let _ = tx.send((n, turn));
            });
        }
        let held = first.wait().await;
        tokio::task::yield_now().await;
        assert!(came.try_recv().is_err(), "the first turn is not over");
        drop(held);
        let (n, turn) = came.recv().await.unwrap();
        assert_eq!(n, 2);
        tokio::task::yield_now().await;
        assert!(came.try_recv().is_err(), "the second turn is not over");
        drop(turn);
        assert_eq!(came.recv().await.unwrap().0, 3);
    }

    #[tokio::test]
    async fn a_dropped_ticket_does_not_let_the_next_one_in_while_a_turn_is_held() {
        let turns = Turns::default();
        let held = turns.ticket().wait().await;
        let (second, third) = (turns.ticket(), turns.ticket());
        let (tx, mut came) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let turn = third.wait().await;
            let _ = tx.send(turn);
        });
        drop(second);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(came.try_recv().is_err(), "the first turn is not over");
        drop(held);
        assert!(came.recv().await.is_some());
    }

    #[tokio::test]
    async fn a_ticket_dropped_after_its_turn_came_passes_the_turn_on() {
        let turns = Turns::default();
        let held = turns.ticket().wait().await;
        let (second, third) = (turns.ticket(), turns.ticket());
        drop(held);
        drop(second);
        let turn = third.wait().await;
        let last = turns.ticket();
        drop(turn);
        last.wait().await;
    }
}
