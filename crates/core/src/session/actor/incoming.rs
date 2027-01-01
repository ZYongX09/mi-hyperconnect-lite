//! Single-owner, session-local admission for phone-initiated main screens.
use super::{LogicalConnection, PhysicalActor, command::close_frame};
use crate::{
    LinkKind, Result,
    features::desktop::{self, Availability, Outcome},
    protocol::messages::{lyra::ServiceRequest, upgrade},
    session::{
        CAST_SERVICE, MEDIUM_LAN, MEDIUM_LAN1, MEDIUM_P2P, TRUST_PAIR,
        incoming_cast::{Direct, Notice, Policy, Request, Ticket},
    },
};
use anyhow::ensure;

pub(super) struct IncomingCast {
    request: Request,
    full: Option<u32>,
    accepted: Option<LinkKind>,
    offered: bool,
    sync_failed: bool,
}

impl IncomingCast {
    pub(super) fn sync_owner(&self) -> Option<(&Ticket, u32)> {
        let full = self.full?;
        (self.request.policy == Policy::AllowDirect
            && self.request.live()
            && !self.sync_failed
            && self.offered
            && self.owns_direct(full))
        .then_some((&self.request.ticket, full))
    }

    fn owns_direct(&self, full: u32) -> bool {
        self.request.policy != Policy::Lan
            && self.full == Some(full)
            && self.accepted == Some(LinkKind::Direct)
    }
}

fn expected_route(link: Option<LinkKind>, physical: u8) -> bool {
    matches!(
        (link, physical),
        (Some(LinkKind::Lan), 0) | (Some(LinkKind::Direct), 1)
    )
}

fn eligible_sync(physical: u8, trust: u32, full: u32, bound: Option<u32>) -> bool {
    physical == 0 && trust == TRUST_PAIR && full != 0 && bound.is_none()
}

fn requested_link(
    request: &ServiceRequest,
    query: Option<&[u8]>,
    policy: Policy,
) -> std::result::Result<LinkKind, Outcome> {
    if request.trust() != TRUST_PAIR || request.service() != CAST_SERVICE {
        return Err(Outcome::InvalidResponse);
    }
    match (request.medium, query) {
        (None | Some(MEDIUM_LAN | MEDIUM_LAN1), None) if policy == Policy::InspectGroup => {
            Err(Outcome::GroupNotRequested)
        }
        (None | Some(MEDIUM_LAN | MEDIUM_LAN1), None) => Ok(LinkKind::Lan),
        (Some(MEDIUM_P2P), Some(bytes)) => {
            upgrade::check_phone_go_query(bytes).map_err(Outcome::DirectRejected)?;
            if policy == Policy::Lan {
                return Err(Outcome::DirectRequired);
            }
            Ok(LinkKind::Direct)
        }
        _ => Err(Outcome::DirectRejected(
            upgrade::DirectRejection::RequestMedium,
        )),
    }
}

impl PhysicalActor {
    pub(super) fn arm_incoming_cast(&mut self, request: Request) -> bool {
        if !request.live()
            || self.closing.is_some()
            || self.incoming_cast.is_some()
            || self.secondary.is_some()
            || self.upgrade.is_some()
            || self
                .connections
                .values()
                .any(|c| c.service == CAST_SERVICE || c.upgrade.is_client())
            || desktop::status(&self.session) != Availability::Ready
        {
            return false;
        }
        self.incoming_cast = Some(IncomingCast {
            request,
            full: None,
            accepted: None,
            offered: false,
            sync_failed: false,
        });
        true
    }

    pub(super) fn can_accept_cast_sync(&self, physical: u8, trust: u32, full: u32) -> bool {
        self.incoming_cast.as_ref().is_some_and(|incoming| {
            incoming.request.live()
                && eligible_sync(physical, trust, full, incoming.full)
                && self.closing.is_none()
                && self.secondary.is_none()
                && self.upgrade.is_none()
                && desktop::status(&self.session) == Availability::Ready
        })
    }

    pub(super) fn bind_incoming_cast(&mut self, full: u32) -> Result<()> {
        let Some(slot) = &mut self.incoming_cast else {
            anyhow::bail!("no CAST receiver")
        };
        ensure!(
            slot.full.is_none() && slot.request.live(),
            "CAST receiver no longer available"
        );
        slot.full = Some(full);
        Ok(())
    }

    pub(super) fn admit_linux_request(
        &mut self,
        c: &mut LogicalConnection,
        request: &ServiceRequest,
        query: Option<&[u8]>,
    ) -> bool {
        use crate::protocol::service::{MISHARE_TRANSFER, PC_MISHARE_TRANSFER};
        if c.cast_sync.is_some() {
            return self.admit_cast_sync_request(c, request, query);
        }
        match c.service.as_str() {
            PC_MISHARE_TRANSFER | MISHARE_TRANSFER => {
                if c.file_lease.is_none() {
                    c.file_lease = crate::session::incoming_cast::file_lease().ok();
                }
                return c.file_lease.is_some();
            }
            CAST_SERVICE => {}
            _ => return true,
        }
        let Some(slot) = &mut self.incoming_cast else {
            return false;
        };
        if slot.full != Some(c.full)
            || !slot.request.live()
            || c.outgoing
            || c.closing
            || c.trust != TRUST_PAIR
            || self.closing.is_some()
            || !c.auth.complete()
        {
            return false;
        }
        let decision = requested_link(request, query, slot.request.policy);
        if c.service_responded {
            return decision.is_ok_and(|kind| slot.accepted == Some(kind))
                && (slot.accepted != Some(LinkKind::Direct) || c.upgrade.is_client());
        }
        let decision = decision.and_then(|kind| {
            if slot.accepted.is_some()
                || desktop::status(&self.session) != Availability::Ready
                || c.physical != 0
                || self.secondary.is_some()
                || self.upgrade.is_some()
                || self
                    .connections
                    .values()
                    .any(|other| other.upgrade.is_client())
            {
                return Err(Outcome::ChannelClosed);
            }
            if kind == LinkKind::Direct {
                let opts = &self.session.inner.options;
                if !opts
                    .wifi_capabilities
                    .is_some_and(crate::WifiCapabilities::supports_gc)
                    || !opts
                        .p2p_device_address
                        .as_deref()
                        .is_some_and(crate::transport::p2p_win::valid_mac)
                    || crate::discovery::is_peer_default_gateway(
                        self.primary_route.0,
                        self.primary_route.1,
                    )
                {
                    return Err(Outcome::DirectUnavailable);
                }
            }
            Ok(kind)
        });
        match decision {
            Ok(kind) => {
                slot.accepted = Some(kind);
                slot.request.notify(Notice::Accepted(kind))
            }
            Err(e) => {
                slot.request.notify(Notice::Failed(e));
                false
            }
        }
    }

    pub(super) fn cast_owns_upgrade(&self) -> bool {
        self.incoming_cast
            .as_ref()
            .is_some_and(|slot| slot.accepted == Some(LinkKind::Direct))
    }

    pub(super) fn cast_sdk_allowed(&self, c: &LogicalConnection) -> bool {
        self.incoming_cast.as_ref().is_some_and(|slot| {
            slot.request.live()
                && slot.request.policy != Policy::InspectGroup
                && slot.full == Some(c.full)
                && expected_route(slot.accepted, c.physical)
                && (c.physical == 0 || (slot.offered && self.secondary_ready))
        })
    }

    pub(super) fn cast_introduction_allowed(&self, c: &LogicalConnection) -> bool {
        self.incoming_cast.as_ref().is_some_and(|slot| {
            slot.request.policy == Policy::AllowDirect
                && slot.owns_direct(c.full)
                && slot.offered
                && slot.request.live()
        }) && c.service == CAST_SERVICE
            && !c.outgoing
            && !c.closing
            && c.physical == 0
            && c.auth.complete()
            && c.trust == TRUST_PAIR
            && c.service_responded
            && c.phase == 3
            && c.upgrade.is_client()
            && !c.upgrade.is_expired(std::time::Instant::now())
            && self.closing.is_none()
            && *self.session.desktop_availability().borrow() == Availability::Ready
    }

    pub(super) fn pending_cast_upgrade(&self, direct: &Direct) -> bool {
        self.secondary.is_none()
            && self.upgrade.is_none()
            && self
                .incoming_cast
                .as_ref()
                .is_some_and(|slot| slot.request.ticket.same(&direct.ticket))
            && self.connections.get(&direct.full).is_some_and(|c| {
                c.local == direct.local
                    && c.remote == direct.remote
                    && self.cast_introduction_allowed(c)
            })
    }

    pub(super) fn fail_cast_upgrade(&self, full: u32) {
        if let Some(slot) = self
            .incoming_cast
            .as_ref()
            .filter(|slot| slot.owns_direct(full))
        {
            slot.request.notify(Notice::Failed(Outcome::DirectFailed));
        }
    }

    pub(super) fn offer_cast_upgrade(&mut self, c: &LogicalConnection, frame: &[u8]) {
        let Some(slot) = self
            .incoming_cast
            .as_mut()
            .filter(|slot| slot.owns_direct(c.full))
        else {
            return;
        };
        if slot.offered
            || !slot.request.live()
            || !c.upgrade.is_client()
            || c.physical != 0
            || !c.service_responded
            || c.closing
            || c.outgoing
            || !c.auth.complete()
        {
            return;
        }
        slot.offered = true;
        let notice = match upgrade::phone_go_offer(frame) {
            Ok(offer) => slot.request.group_notice(c.full, c.local, c.remote, offer),
            Err(reason) => {
                tracing::warn!(target: "session", "[desktop] Direct offer rejected before scan: {reason:?}");
                Notice::Failed(Outcome::DirectRejected(reason))
            }
        };
        slot.request.notify(notice);
    }

    pub(super) fn stop_unverified_cast(&mut self) {
        if let Some(slot) = self.incoming_cast.as_mut() {
            slot.sync_failed = true;
            slot.request.notify(Notice::Failed(Outcome::ChannelClosed));
        }
    }

    pub(super) fn report_cast_association_failure(&self, full: u32) {
        if let Some(slot) = self
            .incoming_cast
            .as_ref()
            .filter(|slot| slot.full == Some(full))
            && self
                .connections
                .get(&full)
                .is_some_and(|c| !c.channel_ready)
        {
            slot.request
                .notify(Notice::Failed(Outcome::AssociationFailed));
        }
    }

    pub(super) fn deliver_incoming_cast(&mut self, full: u32, channel: crate::session::Channel) {
        let Some(c) = self.connections.get_mut(&full) else {
            return;
        };
        let delivered = self.incoming_cast.as_ref().is_some_and(|slot| {
            slot.full == Some(full)
                && c.auth.complete()
                && c.service_responded
                && !c.outgoing
                && !c.closing
                && !c.channel_ready
                && c.trust == TRUST_PAIR
                && c.channel_generation == Some(channel.generation())
                && c.channel
                    .as_ref()
                    .is_some_and(|ch| std::sync::Arc::ptr_eq(&ch.inner, &channel.inner))
                && expected_route(slot.accepted, c.physical)
                && slot.accepted == Some(channel.link_kind())
                && (c.physical == 0
                    || (self.secondary_ready
                        && slot.offered
                        && self.secondary_route == Some((channel.local_ip(), channel.peer_ip()))))
                && slot.request.notify(Notice::Ready(channel.clone()))
        });
        if delivered {
            c.channel_ready = true;
        } else {
            channel.notify_closed("inactive CAST receiver".into());
        }
    }

    pub(super) async fn reap_incoming_cast(&mut self) {
        let Some(slot) = &self.incoming_cast else {
            return;
        };
        if !slot.request.live()
            || slot.sync_failed
            || self.closing.is_some()
            || slot
                .full
                .is_some_and(|full| !self.connections.contains_key(&full))
        {
            let ticket = slot.request.ticket.clone();
            self.end_incoming_cast(&ticket).await;
        }
    }

    pub(super) async fn end_incoming_cast(&mut self, ticket: &Ticket) {
        if self
            .incoming_cast
            .as_ref()
            .is_none_or(|s| !s.request.ticket.same(ticket))
        {
            return;
        }
        let owned_direct = self.cast_owns_upgrade();
        let Some(full) = self.incoming_cast.take().and_then(|slot| slot.full) else {
            return;
        };
        if owned_direct && self.upgrade.as_ref().is_some_and(|u| u.full == full) {
            self.fail_upgrade(full, "CAST receiver stopped".into());
        }
        if self
            .connections
            .get(&full)
            .is_some_and(|c| !c.outgoing && c.service == CAST_SERVICE)
            && let Some(c) = self.connections.remove(&full)
        {
            if let Some(ch) = &c.channel {
                ch.notify_closed("CAST receiver finished".into());
            }
            if self.physical_active(c.physical) && !c.closing {
                let _ = self.queue_on(c.physical, &close_frame(&c));
            }
        }
        self.close_cast_sync(ticket);
        if owned_direct
            && self.secondary_ready
            && self.upgrade.is_none()
            && self
                .secondary
                .as_ref()
                .is_some_and(|link| link.kind() == LinkKind::Direct)
            && !self.connections.values().any(|c| c.physical == 1)
        {
            let _ = self.retire_secondary("CAST receiver finished").await;
        }
        if owned_direct && self.secondary.is_none() {
            // A failed Wi-Fi association has no secondary transport to retire.
            self.lan_handoff.secondary_ended(std::time::Instant::now());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::messages::lyra::make_service_request;

    #[test]
    fn new_lan_sync_is_single_use_and_never_admits_a_secondary_or_file_peer() {
        assert!(eligible_sync(0, TRUST_PAIR, 1, None));
        for (physical, trust, id, existing) in [
            (1, TRUST_PAIR, 1, None),
            (0, 48, 1, None),
            (0, TRUST_PAIR, 0, None),
            (0, TRUST_PAIR, 1, Some(1)),
            (0, TRUST_PAIR, 2, Some(1)),
        ] {
            assert!(!eligible_sync(physical, trust, id, existing));
        }
    }

    #[test]
    fn device_sync_requires_the_live_direct_waiter_and_its_offer() {
        for policy in [Policy::Lan, Policy::InspectGroup, Policy::AllowDirect] {
            let (request, listener) = crate::session::incoming_cast::pair(policy);
            let mut slot = IncomingCast {
                request,
                full: Some(9),
                accepted: Some(LinkKind::Direct),
                offered: false,
                sync_failed: false,
            };
            assert!(slot.sync_owner().is_none());
            slot.offered = true;
            assert_eq!(slot.sync_owner().is_some(), policy == Policy::AllowDirect);
            slot.accepted = Some(LinkKind::Lan);
            assert!(slot.sync_owner().is_none());
            slot.accepted = Some(LinkKind::Direct);
            drop(listener);
            assert!(slot.sync_owner().is_none());
        }
    }

    #[test]
    fn sdk_is_bound_to_the_accepted_physical_even_after_upgrade_failure() {
        for physical in [0, 1, 2] {
            assert_eq!(expected_route(Some(LinkKind::Lan), physical), physical == 0);
            assert_eq!(
                expected_route(Some(LinkKind::Direct), physical),
                physical == 1
            );
            assert!(!expected_route(None, physical));
            assert!(!expected_route(Some(LinkKind::Ble), physical));
        }
    }

    #[test]
    fn ambiguous_or_mismatched_transport_never_falls_back_to_lan() {
        use Policy::{AllowDirect, InspectGroup, Lan};
        use upgrade::DirectRejection;
        let mut req = make_service_request(CAST_SERVICE.into(), vec![], TRUST_PAIR, 20000, None);
        assert_eq!(requested_link(&req, None, Lan), Ok(LinkKind::Lan));
        assert_eq!(requested_link(&req, None, AllowDirect), Ok(LinkKind::Lan));
        assert_eq!(
            requested_link(&req, None, InspectGroup),
            Err(Outcome::GroupNotRequested)
        );
        req.medium = Some(MEDIUM_P2P);
        assert_eq!(
            requested_link(&req, None, AllowDirect),
            Err(Outcome::DirectRejected(DirectRejection::RequestMedium))
        );
        assert_eq!(
            requested_link(&req, Some(&[0xff]), AllowDirect),
            Err(Outcome::DirectRejected(DirectRejection::QueryFrame))
        );
        let gc_only = upgrade::desktop_gc_query("");
        for policy in [Lan, InspectGroup, AllowDirect] {
            assert_eq!(
                requested_link(&req, Some(&gc_only), policy),
                Err(Outcome::DirectRejected(DirectRejection::ServerCapability))
            );
        }
        let query = [
            8, 2, 26, 26, 10, 2, 8, 32, 16, 1, 24, 0, 32, 1, 42, 14, 8, 32, 16, 32, 26, 8, 8, 1,
            16, 5, 24, 0, 32, 1,
        ];
        let body = crate::protocol::messages::lyra::LogicalBody::ServiceRequest {
            request: req.clone(),
            upgrade_query: Some(query.to_vec()),
        }
        .encode_inner();
        let crate::protocol::messages::lyra::LogicalBody::ServiceRequest {
            request,
            upgrade_query,
        } = crate::protocol::messages::lyra::LogicalBody::decode_inner(&body).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            requested_link(&request, upgrade_query.as_deref(), Lan),
            Err(Outcome::DirectRequired)
        );
        for policy in [InspectGroup, AllowDirect] {
            assert_eq!(
                requested_link(&request, upgrade_query.as_deref(), policy),
                Ok(LinkKind::Direct)
            );
        }
        req.medium = Some(MEDIUM_LAN);
        assert_eq!(
            requested_link(&req, Some(&query), AllowDirect),
            Err(Outcome::DirectRejected(DirectRejection::RequestMedium))
        );
        req.trust = Some(48);
        assert!(requested_link(&req, None, AllowDirect).is_err());
        req.trust = Some(TRUST_PAIR);
        req.service = Some(crate::protocol::service::RECENT_APPS.into());
        assert!(requested_link(&req, None, AllowDirect).is_err());
    }
}
