//! Single-owner, session-local admission for phone-initiated main screens.
use super::{LogicalConnection, PhysicalActor, command::close_frame};
use crate::{
    LinkKind, Result,
    features::desktop::{self, Availability, Outcome},
    protocol::messages::{lyra::ServiceRequest, upgrade},
    session::{
        CAST_SERVICE, MEDIUM_LAN, MEDIUM_LAN1, MEDIUM_P2P, TRUST_PAIR,
        incoming_cast::{Notice, Request, Ticket},
    },
};
use anyhow::ensure;

pub(super) struct IncomingCast {
    request: Request,
    full: Option<u32>,
}

fn eligible_sync(physical: u8, trust: u32, full: u32, bound: Option<u32>) -> bool {
    physical == 0 && trust == TRUST_PAIR && full != 0 && bound.is_none()
}

fn requested_link(
    request: &ServiceRequest,
    query: Option<&[u8]>,
) -> std::result::Result<LinkKind, Outcome> {
    if request.trust() != TRUST_PAIR || request.service() != CAST_SERVICE {
        return Err(Outcome::InvalidResponse);
    }
    match (request.medium, query) {
        (None | Some(MEDIUM_LAN | MEDIUM_LAN1), None) => Ok(LinkKind::Lan),
        (Some(MEDIUM_P2P), Some(bytes)) if upgrade::query_medium(bytes) == Some(MEDIUM_P2P) => {
            Ok(LinkKind::Direct)
        }
        _ => Err(Outcome::UnsupportedTransport),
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

    pub(super) fn admit_cast_request(
        &self,
        c: &LogicalConnection,
        request: &ServiceRequest,
        query: Option<&[u8]>,
    ) -> bool {
        let Some(slot) = &self.incoming_cast else {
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
        if c.service_responded {
            return requested_link(request, query) == Ok(LinkKind::Lan);
        }
        let decision = if desktop::status(&self.session) != Availability::Ready || c.physical != 0 {
            Err(Outcome::ChannelClosed)
        } else {
            requested_link(request, query)
        };
        match decision {
            Ok(LinkKind::Lan) => slot.request.notify(Notice::Accepted),
            Ok(_) => {
                slot.request.notify(Notice::Failed(Outcome::DirectRequired));
                false
            }
            Err(e) => {
                slot.request.notify(Notice::Failed(e));
                false
            }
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
                && channel.link_kind() == LinkKind::Lan
                && c.physical == 0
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
        let Some(full) = self.incoming_cast.take().and_then(|slot| slot.full) else {
            return;
        };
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
    fn ambiguous_or_mismatched_transport_never_falls_back_to_lan() {
        let mut req = make_service_request(CAST_SERVICE.into(), vec![], TRUST_PAIR, 20000, None);
        assert_eq!(requested_link(&req, None), Ok(LinkKind::Lan));
        req.medium = Some(MEDIUM_P2P);
        assert!(requested_link(&req, None).is_err());
        assert!(requested_link(&req, Some(&[0xff])).is_err());
        let query = upgrade::query("", upgrade::UpgradeMedium::P2p);
        assert_eq!(requested_link(&req, Some(&query)), Ok(LinkKind::Direct));
        req.medium = Some(MEDIUM_LAN);
        assert!(requested_link(&req, Some(&query)).is_err());
        req.trust = Some(48);
        assert!(requested_link(&req, None).is_err());
        req.trust = Some(TRUST_PAIR);
        req.service = Some(crate::protocol::service::RECENT_APPS.into());
        assert!(requested_link(&req, None).is_err());
    }
}
