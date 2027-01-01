//! A desktop handoff owns the Wi-Fi lease until the CAST channel has been retired.
use super::{
    Channel, DEFAULT_P2P_JOIN_TIMEOUT, Direct, LinkKind, Outcome, Session, UpgradeOffer, attach,
    detect_wlan, on_link, prepare_activation,
};
use crate::session::SessionState;
use std::{fs::File, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    sync::oneshot,
    task::JoinHandle,
    time::{Instant, timeout, timeout_at},
};

pub(crate) struct CastRoute {
    interface: String,
    local: Ipv4Addr,
    peer: Ipv4Addr,
    generation: u64,
}

impl CastRoute {
    fn on_interface(&self, interfaces: &[if_addrs::Interface]) -> bool {
        if !self.local.is_private()
            || !self.peer.is_private()
            || interfaces.iter().any(|i| i.ip() == self.peer)
        {
            return false;
        }
        let mut owners = interfaces.iter().filter(|i| i.ip() == self.local);
        owners.next().is_some_and(|i| i.name == self.interface
            && matches!(&i.addr, if_addrs::IfAddr::V4(v4) if on_link(self.local, v4.netmask, self.peer)))
            && owners.next().is_none()
    }

    pub(crate) fn valid(&self, session: &Session) -> bool {
        matches!(
            session.state(),
            SessionState::Active {
                kind: LinkKind::Direct
            }
        ) && !session.is_closed()
            && session.lifecycle().generation() == self.generation
            && session.local_ip() == self.local
            && session.peer_ip() == self.peer
            && if_addrs::get_if_addrs().is_ok_and(|ifaces| self.on_interface(&ifaces))
    }
}

pub(crate) struct CastLink {
    ready: oneshot::Receiver<Result<CastRoute, Outcome>>,
    release: oneshot::Sender<()>,
    restored: JoinHandle<bool>,
}

impl CastLink {
    pub(crate) fn start(
        session: Session,
        direct: Direct,
        offer: UpgradeOffer,
        exclusive: Arc<File>,
    ) -> Self {
        let (tx, ready) = oneshot::channel();
        let (release, mut stop) = oneshot::channel();
        let restored = tokio::spawn(async move {
            let _exclusive = exclusive;
            if let Err(error) = check_offer(&offer) {
                let _ = tx.send(Err(error));
                return true;
            }
            let Ok(_busy) = Channel::claim_radio() else {
                let _ = tx.send(Err(Outcome::Busy));
                return true;
            };
            let Some(adapter) = detect_wlan()
                .await
                .filter(|a| Direct::advertised(&session, &a.mac_address))
            else {
                let _ = tx.send(Err(Outcome::DirectUnavailable));
                return true;
            };
            let channel = Channel::Cast(direct.clone());
            let iface = &adapter.interface_name;
            let mac = &adapter.mac_address;
            let wifi = &offer.wifi;
            let deadline = Instant::now() + DEFAULT_P2P_JOIN_TIMEOUT;
            let prepared = tokio::select! {
                biased;
                _ = &mut stop => return true,
                prepared = timeout_at(deadline, prepare_activation(&session, &channel, iface, mac, wifi)) => prepared,
            };
            let Ok(Ok(prepared)) = prepared else {
                let _ = tx.send(Err(Outcome::DirectPrepareFailed));
                return true;
            };
            let changes = tokio::select! {
                biased;
                _ = &mut stop => return true,
                checked = timeout_at(deadline, prepared.check_cast(wifi)) => match checked {
                    Ok(Ok(changes)) => changes,
                    _ => {
                        let _ = tx.send(Err(Outcome::DirectPrepareFailed));
                        return true;
                    }
                },
            };
            if !matches!(
                timeout_at(deadline, direct.pending(&session, prepared.displaced_lan)).await,
                Ok(true)
            ) || stop.try_recv() != Err(oneshot::error::TryRecvError::Empty)
                || Instant::now() >= deadline
            {
                let _ = tx.send(Err(Outcome::ChannelClosed));
                return true;
            }
            // Never cancel AddAndActivateConnection2 in flight: its reply identifies the profile to restore.
            let Ok(lease) = prepared.start(iface, wifi).await else {
                let _ = tx.send(Err(Outcome::DirectActivationFailed));
                return false;
            };
            let join = async {
                let local = lease
                    .wait_for_cast_ip(iface, wifi.kcp_ip, changes, deadline)
                    .await?;
                let route = CastRoute {
                    interface: iface.clone(),
                    local,
                    peer: wifi.kcp_ip,
                    generation: session.lifecycle().generation().wrapping_add(1),
                };
                if !if_addrs::get_if_addrs().is_ok_and(|ifaces| route.on_interface(&ifaces)) {
                    return Err(Outcome::DirectAddressFailed);
                }
                let attached = timeout(
                    Duration::from_secs(7),
                    attach(&session, &channel, &offer, mac, local, lease.displaced_lan),
                )
                .await;
                if !matches!(attached, Ok(Ok(()))) || !route.valid(&session) {
                    return Err(Outcome::DirectAttachFailed);
                }
                Ok(route)
            };
            tokio::select! {
                biased;
                _ = &mut stop => {},
                result = join => {
                    if tx.send(result).is_ok() {
                        let _ = stop.await;
                    }
                }
            }
            let restored = matches!(
                timeout(Duration::from_secs(12), lease.restore()).await,
                Ok(Ok(()))
            );
            if !restored {
                tracing::warn!(
                    "[desktop] previous Wi-Fi restoration not confirmed; check NetworkManager"
                );
            }
            restored
        });
        Self {
            ready,
            release,
            restored,
        }
    }

    pub(crate) async fn route(&mut self) -> Result<CastRoute, Outcome> {
        (&mut self.ready)
            .await
            .unwrap_or(Err(Outcome::DirectFailed))
    }

    pub(crate) async fn finish(self) -> bool {
        let _ = self.release.send(());
        self.restored.await.unwrap_or(false)
    }
}

pub(super) fn check_offer(offer: &UpgradeOffer) -> Result<(), Outcome> {
    offer.check_desktop_group().map_err(Outcome::DirectRejected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use if_addrs::{IfAddr, Ifv4Addr, Interface};

    #[test]
    fn direct_route_rejects_ambiguous_virtual_or_self_endpoints() {
        let route = CastRoute {
            interface: "wlan0".into(),
            local: Ipv4Addr::new(192, 168, 49, 20),
            peer: Ipv4Addr::new(192, 168, 49, 1),
            generation: 2,
        };
        let iface = |name: &str, ip| Interface {
            name: name.into(),
            addr: IfAddr::V4(Ifv4Addr {
                ip,
                netmask: Ipv4Addr::new(255, 255, 255, 0),
                prefixlen: 24,
                broadcast: None,
            }),
            index: Some(1),
        };
        let good = iface("wlan0", route.local);
        let other = iface("tun0", route.local);
        assert!(route.on_interface(std::slice::from_ref(&good)));
        assert!(!route.on_interface(std::slice::from_ref(&other)));
        assert!(!route.on_interface(&[good.clone(), other]));
        assert!(!route.on_interface(&[good, iface("other", route.peer)]));
    }

    #[tokio::test]
    async fn failed_attachment_still_awaits_restore_and_reports_failure() {
        let (tx, ready) = oneshot::channel();
        let (release, stop) = oneshot::channel();
        let restored = tokio::spawn(async move {
            let _ = tx.send(Err(Outcome::DirectFailed));
            stop.await.unwrap();
            false
        });
        let mut link = CastLink {
            ready,
            release,
            restored,
        };
        assert!(matches!(link.route().await, Err(Outcome::DirectFailed)));
        assert!(!link.finish().await);
    }
}
