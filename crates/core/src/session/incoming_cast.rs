//! A fresh inbound CAST belongs to one explicit waiter, never the shared CAST pool.
use super::{Channel, Command, LinkKind, Session};
use crate::{features::desktop::Outcome, protocol::messages::upgrade::UpgradeOffer};
use std::{fs::File, path::Path, sync::Arc, time::Duration};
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
pub(crate) struct Ticket(Arc<()>);

impl Ticket {
    pub(super) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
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
    pub async fn pending(&self, session: &Session) -> bool {
        let (reply, ack) = oneshot::channel();
        let command = Command::CheckCastUpgrade {
            direct: self.clone(),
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
    let ticket = Ticket(Arc::new(()));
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
