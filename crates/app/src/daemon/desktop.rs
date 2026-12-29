use super::{Account, AccountRecord, BTreeMap, ConnectedPeer, Duration, PeerKey, tmpsc};
use crate::ipc::desktop::Check;
use mi_core::features::desktop::{self, Outcome};
use tokio::{sync::oneshot, task::JoinHandle};

#[derive(Default)]
pub(super) struct CheckSlot {
    task: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
}

fn unique_phone<T>(mut phones: impl Iterator<Item = T>) -> Result<T, Outcome> {
    let phone = phones.next().ok_or(Outcome::NoPhone)?;
    if phones.next().is_some() {
        return Err(Outcome::MultiplePhones);
    }
    Ok(phone)
}

impl CheckSlot {
    pub(super) fn start(
        &mut self,
        check: Check,
        reply: tmpsc::Sender<Outcome>,
        sessions: &BTreeMap<PeerKey, ConnectedPeer>,
        active: Option<&(AccountRecord, Account)>,
        running: bool,
    ) {
        if reply.is_closed() {
            return;
        }
        let Some((record, _)) = active.filter(|_| running) else {
            let _ = reply.try_send(Outcome::NoPhone);
            return;
        };
        let selected = unique_phone(sessions.values().filter(|p| {
            p.endpoint.device_type == 1
                && !p.session.is_closed()
                && p.session.peer_device_id().is_some()
                && p.session.account().account_key() == record.id
        }));
        let phone = match selected {
            Ok(phone) => phone,
            Err(outcome) => {
                let _ = reply.try_send(outcome);
                return;
            }
        };
        if check == Check::Status {
            let _ = reply.try_send(Outcome::Capability(desktop::status(&phone.session)));
            return;
        }
        if self
            .task
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
        {
            let _ = reply.try_send(Outcome::Busy);
            return;
        }
        let session = phone.session.clone();
        let (cancel, cancelled) = oneshot::channel();
        let task = tokio::spawn(async move {
            let stop = async {
                tokio::select! {
                    _ = reply.closed() => {},
                    _ = cancelled => {},
                }
            };
            let result = match check {
                Check::View => desktop::view(&session, stop).await,
                Check::Probe => desktop::probe(&session, stop).await,
                Check::Inspect => desktop::inspect(&session, stop).await,
                Check::Listen | Check::Receive => {
                    desktop::receive(&session, stop, check == Check::Receive).await
                }
                Check::Status => unreachable!(),
            };
            let _ = reply.try_send(result);
        });
        self.task = Some((cancel, task));
    }

    pub(super) async fn stop(&mut self) {
        if let Some((cancel, mut task)) = self.task.take() {
            let _ = cancel.send(());
            if tokio::time::timeout(Duration::from_secs(5), &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_guess_between_phones() {
        assert_eq!(
            unique_phone(std::iter::empty::<u8>()),
            Err(Outcome::NoPhone)
        );
        assert_eq!(
            unique_phone([1, 2].into_iter()),
            Err(Outcome::MultiplePhones)
        );
        assert_eq!(unique_phone([7].into_iter()), Ok(7));
    }

    #[tokio::test]
    async fn offline_check_does_not_spawn_a_session() {
        let mut slot = CheckSlot::default();
        for mode in [
            Check::Status,
            Check::Probe,
            Check::Inspect,
            Check::View,
            Check::Listen,
            Check::Receive,
        ] {
            let (tx, mut rx) = tmpsc::channel(1);
            slot.start(mode, tx, &BTreeMap::new(), None, false);
            assert_eq!(rx.recv().await, Some(Outcome::NoPhone));
            assert!(slot.task.is_none());
        }
    }
}
