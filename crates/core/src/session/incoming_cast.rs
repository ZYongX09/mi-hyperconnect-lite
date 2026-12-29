//! A fresh inbound CAST belongs to one explicit waiter, never the shared CAST pool.
use super::{Channel, Command, Session};
use crate::features::desktop::Outcome;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

#[derive(Clone)]
pub(crate) struct Ticket(Arc<()>);

impl Ticket {
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(crate) enum Notice {
    Accepted,
    Ready(Channel),
    Failed(Outcome),
}

pub(super) struct Request {
    pub ticket: Ticket,
    notices: mpsc::Sender<Notice>,
}

impl Request {
    pub fn live(&self) -> bool {
        !self.notices.is_closed()
    }

    pub fn notify(&self, notice: Notice) -> bool {
        self.notices.try_send(notice).is_ok()
    }
}

pub(crate) struct Listener {
    ticket: Ticket,
    notices: mpsc::Receiver<Notice>,
}

fn pair() -> (Request, Listener) {
    let (tx, rx) = mpsc::channel(4);
    let ticket = Ticket(Arc::new(()));
    (
        Request {
            ticket: ticket.clone(),
            notices: tx,
        },
        Listener {
            ticket,
            notices: rx,
        },
    )
}

impl Listener {
    pub async fn arm(session: &Session) -> Result<Self, Outcome> {
        let (request, listener) = pair();
        let (reply, ack) = oneshot::channel();
        session
            .inner
            .commands
            .try_send(Command::ListenCast { request, reply })
            .map_err(|_| Outcome::Busy)?;
        match timeout(Duration::from_secs(2), ack).await {
            Ok(Ok(true)) => Ok(listener),
            Ok(Ok(false)) => Err(Outcome::Busy),
            _ => Err(Outcome::ChannelClosed),
        }
    }

    pub async fn next(&mut self) -> Option<Notice> {
        self.notices.recv().await
    }

    pub async fn finish(mut self, session: &Session) -> bool {
        self.notices.close();
        let (reply, ack) = oneshot::channel();
        let command = Command::StopReceivingCast {
            ticket: self.ticket,
            reply,
        };
        matches!(
            timeout(Duration::from_secs(3), async {
                session.inner.commands.send(command).await.ok()?;
                ack.await.ok()
            })
            .await,
            Ok(Some(()))
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_cannot_deliver_to_the_next_waiter() {
        let (first, listener) = pair();
        assert!(first.ticket.same(&listener.ticket));
        let old = listener.ticket.clone();
        drop(listener);
        let (second, mut listener) = pair();
        assert!(!second.ticket.same(&old));
        assert!(!first.live());
        assert!(!first.notify(Notice::Accepted));
        assert!(second.notify(Notice::Failed(Outcome::DirectRequired)));
        assert!(matches!(
            listener.next().await,
            Some(Notice::Failed(Outcome::DirectRequired))
        ));
        drop(second);
        assert!(listener.next().await.is_none());
    }
}
