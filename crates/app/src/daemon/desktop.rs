use super::{Account, AccountRecord, BTreeMap, ConnectedPeer, PeerKey, tmpsc};
use crate::ipc::desktop::Check;
use mi_core::features::desktop::{self, Outcome};
use tokio::{sync::oneshot, task::JoinHandle};

#[derive(Default)]
pub(super) struct CheckSlot {
    task: Option<(oneshot::Sender<()>, JoinHandle<()>)>,
    direct: bool,
}

fn unique_phone<T>(mut phones: impl Iterator<Item = T>) -> Result<T, Outcome> {
    let phone = phones.next().ok_or(Outcome::NoPhone)?;
    if phones.next().is_some() {
        return Err(Outcome::MultiplePhones);
    }
    Ok(phone)
}

impl CheckSlot {
    pub(super) fn direct_active(&self) -> bool {
        self.direct
            && self
                .task
                .as_ref()
                .is_some_and(|(_, task)| !task.is_finished())
    }

    pub(super) fn take_finished_direct(&mut self) -> bool {
        if self.direct && !self.direct_active() {
            self.direct = false;
            self.task.take();
            return true;
        }
        false
    }

    pub(super) fn start(
        &mut self,
        check: Check,
        reply: tmpsc::Sender<desktop::Report>,
        sessions: &BTreeMap<PeerKey, ConnectedPeer>,
        active: Option<&(AccountRecord, Account)>,
        running: bool,
    ) {
        if reply.is_closed() {
            return;
        }
        let Some((record, _)) = active.filter(|_| running) else {
            let _ = reply.try_send(Outcome::NoPhone.into());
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
                let _ = reply.try_send(outcome.into());
                return;
            }
        };
        if check == Check::Status {
            let _ = reply.try_send(Outcome::Capability(desktop::status(&phone.session)).into());
            return;
        }
        if self
            .task
            .as_ref()
            .is_some_and(|(_, task)| !task.is_finished())
        {
            let _ = reply.try_send(Outcome::Busy.into());
            return;
        }
        self.direct = check.reserves_transfer();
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
                Check::InspectGroup => desktop::inspect_group(&session, stop).await,
                Check::RelayDirect => desktop::relay_direct(&session, stop).await,
                Check::MainDirect => desktop::main_direct(&session, stop).await,
                Check::Listen | Check::Receive => {
                    desktop::receive(&session, stop, check == Check::Receive).await
                }
                Check::ListenDirect | Check::ReceiveDirect => {
                    desktop::receive_direct(&session, stop, check == Check::ReceiveDirect).await
                }
                Check::Status => unreachable!(),
            };
            if let Some(reception) = result.reception {
                tracing::info!(
                    "[desktop] receive: {reception:?}, sync={:?}, sync_details={:?}, relay={:?}, first={:?}, controls={:?}, result={:?}, close={:?}, retirement={:?}, restore_unconfirmed={}",
                    result.sync,
                    result.sync_details,
                    result.controls.relay,
                    result.controls.first,
                    result.controls.kinds().collect::<Vec<_>>(),
                    result.outcome,
                    result.close,
                    result.retirement,
                    result.restore_unconfirmed
                );
            }
            let _ = reply.try_send(result);
        });
        self.task = Some((cancel, task));
    }

    pub(super) async fn stop(&mut self) {
        self.direct = false;
        if let Some((cancel, task)) = self.task.take() {
            let _ = cancel.send(());
            // A receiver may still be restoring the previous Wi-Fi after cancellation.
            if task.await.is_err() {
                tracing::warn!("[desktop] receiver cleanup interrupted");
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
    async fn shutdown_waits_for_receiver_cleanup() {
        let (cancel, cancelled) = oneshot::channel();
        let (release, wait) = oneshot::channel();
        let (cleaned, restored) = oneshot::channel();
        let task = tokio::spawn(async move {
            cancelled.await.unwrap();
            wait.await.unwrap();
            cleaned.send(()).unwrap();
        });
        let mut slot = CheckSlot {
            task: Some((cancel, task)),
            direct: true,
        };
        assert!(slot.direct_active());
        assert!(!slot.take_finished_direct());
        let stop = tokio::spawn(async move { slot.stop().await });
        tokio::task::yield_now().await;
        assert!(!stop.is_finished());
        release.send(()).unwrap();
        stop.await.unwrap();
        restored.await.unwrap();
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
            Check::InspectGroup,
            Check::ListenDirect,
            Check::ReceiveDirect,
            Check::RelayDirect,
            Check::MainDirect,
        ] {
            let (tx, mut rx) = tmpsc::channel(1);
            slot.start(mode, tx, &BTreeMap::new(), None, false);
            assert_eq!(rx.recv().await, Some(Outcome::NoPhone.into()));
            assert!(slot.task.is_none());
        }
    }
}
