//! A fresh inbound CAST belongs to one explicit waiter, never the shared CAST pool.
use super::{Channel, Command, LinkKind, Session};
use crate::{
    features::desktop::{
        DeviceSync, Outcome, Retirement, SyncDetails, SyncFrame, SyncMedium, SyncModules,
        SyncRejection,
    },
    protocol::messages::upgrade::UpgradeOffer,
};
use std::{fs::File, path::Path, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

// The directory inode is shared with standalone --send. Do not unlink or rewrite a lock file.
fn network_lease(dir: &Path, exclusive: bool) -> crate::Result<File> {
    let file = File::open(dir)?;
    if exclusive {
        file.try_lock()?;
    } else {
        file.try_lock_shared()?;
    }
    Ok(file)
}

pub(crate) fn file_lease() -> crate::Result<File> {
    let dir = crate::paths::try_data_dir()?;
    if !dir.exists() {
        crate::common::ensure_private_dir_sync(&dir)?;
    }
    network_lease(&dir, false)
        .map_err(|_| anyhow::anyhow!("file transfer unavailable during desktop Wi-Fi handoff"))
}

pub(crate) fn desktop_lease() -> Result<File, Outcome> {
    network_lease(
        &crate::paths::try_data_dir().map_err(|_| Outcome::Busy)?,
        true,
    )
    .map_err(|_| Outcome::Busy)
}

#[derive(Clone)]
pub(crate) struct Ticket(tokio::sync::watch::Sender<(DeviceSync, SyncDetails)>);

impl Ticket {
    pub(super) fn same(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }

    pub(super) fn begin_sync(&self) {
        self.0.send_modify(|state| {
            let attempts = state.1.attempts.saturating_add(1);
            *state = (
                DeviceSync::Requested,
                SyncDetails {
                    attempts,
                    ..Default::default()
                },
            );
        });
    }

    pub(super) fn record_sync(&self, stage: DeviceSync) {
        self.0.send_modify(|state| state.0 = state.0.max(stage));
    }

    pub(super) fn record_exchange(&self, stage: DeviceSync, frame: SyncFrame) {
        // A waiting request must never see a new header paired with an old verdict.
        self.0.send_modify(|state| {
            state.0 = state.0.max(stage);
            state.1.frame = Some(frame);
        });
    }

    pub(super) fn record_module(&self, module: SyncModules) {
        self.0.send_if_modified(|state| {
            let seen = &mut state.1.modules;
            let next = match *seen {
                None => module,
                Some(prior) if prior == module || prior == SyncModules::Both => return false,
                Some(_) => SyncModules::Both,
            };
            *seen = Some(next);
            true
        });
    }

    pub(super) fn record_medium(&self, medium: SyncMedium) {
        self.0.send_modify(|state| state.1.medium = Some(medium));
    }

    pub(super) fn record_frame(&self, frame: SyncFrame) {
        self.0.send_modify(|state| state.1.frame = Some(frame));
    }

    pub(super) fn reject_sync(&self, reason: SyncRejection) {
        self.0.send_modify(|state| {
            state.0 = DeviceSync::Rejected;
            state.1.rejection = Some(reason);
        });
    }

    fn sync(&self) -> (DeviceSync, SyncDetails) {
        *self.0.borrow()
    }
}

#[derive(Clone)]
pub(crate) struct Direct {
    pub(super) ticket: Ticket,
    pub full: u32,
    pub(super) local: u8,
    pub(super) remote: u8,
}

impl Direct {
    pub async fn pending(&self, session: &Session, displacing_lan: bool) -> bool {
        let (reply, ack) = oneshot::channel();
        let command = Command::CheckCastUpgrade {
            direct: self.clone(),
            displacing_lan,
            reply,
        };
        session.inner.commands.try_send(command).is_ok()
            && matches!(timeout(Duration::from_secs(2), ack).await, Ok(Ok(true)))
    }

    pub fn advertised(session: &Session, mac: &str) -> bool {
        session.inner.options.p2p_device_address.as_deref() == Some(mac)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Policy {
    Lan,
    InspectGroup,
    AllowDirect,
}

pub(crate) enum Notice {
    Accepted(LinkKind),
    GroupChecked {
        server_id: bool,
        group_address: bool,
        static_hint: bool,
    },
    Offer(Direct, Box<UpgradeOffer>),
    Ready(Channel),
    Failed(Outcome),
}

pub(super) struct Request {
    pub ticket: Ticket,
    pub policy: Policy,
    notices: mpsc::Sender<Notice>,
}

impl Request {
    pub fn group_notice(&self, full: u32, local: u8, remote: u8, offer: UpgradeOffer) -> Notice {
        match self.policy {
            Policy::Lan => Notice::Failed(Outcome::DirectRequired),
            Policy::InspectGroup => Notice::GroupChecked {
                server_id: !offer.server_id.is_empty(),
                group_address: !offer.wifi.server_mac.is_empty(),
                static_hint: offer.wifi.client_ip.is_some(),
            },
            Policy::AllowDirect => Notice::Offer(
                Direct {
                    ticket: self.ticket.clone(),
                    full,
                    local,
                    remote,
                },
                Box::new(offer),
            ),
        }
    }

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

pub(super) fn pair(policy: Policy) -> (Request, Listener) {
    let (tx, rx) = mpsc::channel(4);
    let ticket = Ticket(Default::default());
    (
        Request {
            ticket: ticket.clone(),
            policy,
            notices: tx,
        },
        Listener {
            ticket,
            notices: rx,
        },
    )
}

impl Listener {
    pub async fn arm(session: &Session, policy: Policy) -> Result<Self, Outcome> {
        let (request, listener) = pair(policy);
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

    pub(crate) fn sync_updates(&self) -> tokio::sync::watch::Receiver<(DeviceSync, SyncDetails)> {
        self.ticket.0.subscribe()
    }

    pub async fn next(&mut self) -> Option<Notice> {
        self.notices.recv().await
    }

    pub async fn finish(mut self, session: &Session) -> (Retirement, DeviceSync, SyncDetails) {
        self.notices.close();
        let retired = self
            .stop(&session.inner.commands, Duration::from_secs(3))
            .await;
        let retired = match retired {
            Retirement::QueueClosed | Retirement::AckLost if session.is_closed() => {
                Retirement::SessionEnded
            }
            other => other,
        };
        let (stage, details) = self.ticket.sync();
        (retired, stage, details)
    }

    async fn stop(&self, commands: &mpsc::Sender<Command>, budget: Duration) -> Retirement {
        use tokio::time::{Instant, timeout_at};
        let deadline = Instant::now() + budget;
        let (reply, ack) = oneshot::channel();
        let command = Command::StopReceivingCast {
            ticket: self.ticket.clone(),
            reply,
        };
        match timeout_at(deadline, commands.send(command)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Retirement::QueueClosed,
            Err(_) => return Retirement::QueueTimeout,
        }
        match timeout_at(deadline, ack).await {
            Ok(Ok(())) => Retirement::Confirmed,
            Ok(Err(_)) => Retirement::AckLost,
            Err(_) => Retirement::AckTimeout,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_transfers_can_overlap_but_not_during_desktop_handoff() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        let a = network_lease(&dir, false).unwrap();
        let b = network_lease(&dir, false).unwrap();
        drop(a);
        assert!(network_lease(&dir, true).is_err());
        drop(b);
        let desktop = network_lease(&dir, true).unwrap();
        assert!(network_lease(&dir, false).is_err());
        assert!(network_lease(&dir, true).is_err());
        drop(desktop);
        assert!(network_lease(&dir, false).is_ok());
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn only_join_permission_can_issue_a_direct_ticket_and_group_data() {
        use crate::protocol::messages::upgrade::{UpgradeMedium, WifiInfo};
        let offer = || UpgradeOffer {
            server_id: Vec::new(),
            medium: UpgradeMedium::P2p,
            role_pair: Some(1),
            wifi: WifiInfo {
                ssid: "DIRECT-test".into(),
                password: "test-only".into(),
                channel: 6,
                kcp_ip: std::net::Ipv4Addr::new(192, 168, 49, 1),
                kcp_port: 12345,
                client_ip: None,
                server_mac: String::new(),
            },
        };
        for policy in [Policy::Lan, Policy::InspectGroup, Policy::AllowDirect] {
            let (request, listener) = pair(policy);
            let notice = request.group_notice(1, 2, 3, offer());
            match (policy, notice) {
                (Policy::Lan, Notice::Failed(Outcome::DirectRequired)) => {}
                (
                    Policy::InspectGroup,
                    Notice::GroupChecked {
                        server_id: false,
                        group_address: false,
                        static_hint: false,
                    },
                ) => {}
                (Policy::AllowDirect, Notice::Offer(direct, _)) => {
                    assert!(direct.ticket.same(&listener.ticket))
                }
                _ => panic!("wrong notice for {policy:?}"),
            }
        }
    }

    #[test]
    fn device_sync_progress_belongs_to_one_ticket_only() {
        let (request, first) = pair(Policy::AllowDirect);
        let (_, second) = pair(Policy::AllowDirect);
        for attempt in 1..=6 {
            request.ticket.begin_sync();
            request.ticket.record_medium(SyncMedium::Other);
            request.ticket.record_frame(SyncFrame::WrongLink);
            request.ticket.reject_sync(SyncRejection::Medium);
            let (stage, details) = first.ticket.sync();
            assert_eq!(stage, DeviceSync::Rejected);
            assert_eq!(details.attempts, attempt);
            assert_eq!(details.rejection, Some(SyncRejection::Medium));
        }
        request.ticket.begin_sync();
        let (stage, details) = first.ticket.sync();
        assert_eq!(stage, DeviceSync::Requested);
        assert_eq!(details.medium, None);
        assert_eq!(details.rejection, None);
        assert_eq!(details.frame, None);
        request.ticket.record_medium(SyncMedium::Wlan);
        request.ticket.record_sync(DeviceSync::Confirmed);
        request.ticket.record_sync(DeviceSync::Sent);
        let (stage, details) = first.ticket.sync();
        assert_eq!(stage, DeviceSync::Confirmed);
        assert_eq!(details.attempts, 7);
        assert_eq!(details.medium, Some(SyncMedium::Wlan));
        assert_eq!(
            second.ticket.sync(),
            (DeviceSync::NotSeen, SyncDetails::default())
        );
    }

    #[test]
    fn side_modules_neither_grant_nor_erase_sync_and_are_scoped_to_one_attempt() {
        let (request, listener) = pair(Policy::AllowDirect);
        let ticket = &request.ticket;
        ticket.begin_sync();
        ticket.record_module(SyncModules::MessageCenter);
        let (stage, details) = listener.ticket.sync();
        assert_eq!(stage, DeviceSync::Requested);
        assert_eq!(details.frame, None);
        assert_eq!(details.modules, Some(SyncModules::MessageCenter));
        ticket.record_exchange(DeviceSync::Replied, SyncFrame::Sdk);
        ticket.record_module(SyncModules::MessageCenter);
        ticket.record_module(SyncModules::Other);
        let (stage, details) = listener.ticket.sync();
        assert_eq!(stage, DeviceSync::Replied);
        assert_eq!(details.frame, Some(SyncFrame::Sdk));
        assert_eq!(details.modules, Some(SyncModules::Both));
        ticket.record_frame(SyncFrame::BadSdkFrame);
        ticket.record_module(SyncModules::MessageCenter);
        assert_eq!(listener.ticket.sync().1.frame, Some(SyncFrame::BadSdkFrame));
        ticket.reject_sync(SyncRejection::DeviceIdentity);
        ticket.record_module(SyncModules::Other);
        assert_eq!(listener.ticket.sync().0, DeviceSync::Rejected);
        ticket.begin_sync();
        assert_eq!(listener.ticket.sync().1.modules, None);
        assert_eq!(listener.ticket.sync().1.frame, None);
    }

    #[tokio::test]
    async fn relay_observes_only_the_matching_waiters_sync() {
        let (request, listener) = pair(Policy::AllowDirect);
        let (unrelated, _) = pair(Policy::AllowDirect);
        request.ticket.begin_sync();
        request.ticket.record_sync(DeviceSync::Accepted);
        let mut updates = listener.sync_updates();
        assert_eq!(updates.borrow_and_update().0, DeviceSync::Accepted);
        unrelated.ticket.record_sync(DeviceSync::Confirmed);
        assert!(!updates.has_changed().unwrap());
        request.ticket.record_sync(DeviceSync::Replied);
        updates.changed().await.unwrap();
        assert_eq!(updates.borrow().0, DeviceSync::Replied);
        request.ticket.begin_sync();
        assert_eq!(updates.borrow().0, DeviceSync::Requested);
        assert_eq!(updates.borrow().1.attempts, 2);
    }

    #[tokio::test]
    async fn listener_teardown_distinguishes_queue_from_ack_failures() {
        let (_, listener) = pair(Policy::AllowDirect);
        let (tx, mut rx) = mpsc::channel(1);
        assert_eq!(
            listener.stop(&tx, Duration::ZERO).await,
            Retirement::AckTimeout
        );
        assert_eq!(
            listener.stop(&tx, Duration::ZERO).await,
            Retirement::QueueTimeout
        );
        drop(rx.recv().await);
        for acknowledged in [true, false] {
            let actor = async {
                let Some(Command::StopReceivingCast { ticket, reply }) = rx.recv().await else {
                    panic!()
                };
                assert!(ticket.same(&listener.ticket));
                if acknowledged {
                    reply.send(()).unwrap();
                }
            };
            let (result, ()) = tokio::join!(listener.stop(&tx, Duration::from_secs(1)), actor);
            assert_eq!(
                result,
                if acknowledged {
                    Retirement::Confirmed
                } else {
                    Retirement::AckLost
                }
            );
        }
        drop(rx);
        assert_eq!(
            listener.stop(&tx, Duration::from_secs(1)).await,
            Retirement::QueueClosed
        );
    }

    #[tokio::test]
    async fn cancellation_cannot_deliver_to_the_next_waiter() {
        let (first, listener) = pair(Policy::AllowDirect);
        assert!(first.policy == Policy::AllowDirect && first.ticket.same(&listener.ticket));
        let old = listener.ticket.clone();
        drop(listener);
        let (second, mut listener) = pair(Policy::Lan);
        assert!(second.policy == Policy::Lan && !second.ticket.same(&old));
        assert!(!first.live());
        assert!(!first.notify(Notice::Accepted(LinkKind::Direct)));
        assert!(second.notify(Notice::Failed(Outcome::DirectRequired)));
        assert!(matches!(
            listener.next().await,
            Some(Notice::Failed(Outcome::DirectRequired))
        ));
        drop(second);
        assert!(listener.next().await.is_none());
    }
}
