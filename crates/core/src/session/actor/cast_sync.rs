//! Device sync on a phone-initiated Direct link is scoped to its CAST receiver.
use super::{LogicalConnection, PhysicalActor, command::close_frame, logical::network_transport};
use crate::{
    LinkKind, Result,
    features::desktop::{self, Availability, DeviceSync, SyncMedium, SyncRejection},
    protocol::messages::{
        data::NetworkingPayload,
        device::{
            NetworkDevice, NetworkingEnvelope, encode_networking_reply, encode_networking_sync,
        },
        lyra::{LogicalBody, ServiceRequest},
    },
    session::{
        CAST_SERVICE, MEDIUM_P2P, NETWORKING, SessionState, TRUST_PAIR, incoming_cast::Ticket,
    },
};
use prost::Message;

fn eligible(service: &str, trust: u32, full: u32, cached: Option<u64>) -> bool {
    service == NETWORKING && trust == TRUST_PAIR && full != 0 && matches!(cached, None | Some(6))
}

// The logical request type can be WLAN even on an authenticated P2P carrier.
// Only the parent CAST selects the route, never this field.
fn sync_medium(request: &ServiceRequest) -> SyncMedium {
    match request.medium {
        None => SyncMedium::Omitted,
        Some(MEDIUM_P2P) => SyncMedium::Direct,
        Some(crate::session::MEDIUM_LAN) => SyncMedium::Wlan,
        Some(_) => SyncMedium::Other,
    }
}

fn check_request(request: &ServiceRequest, query: Option<&[u8]>) -> Result<(), SyncRejection> {
    if request.service() != NETWORKING {
        return Err(SyncRejection::Service);
    }
    match request.trust {
        None => return Err(SyncRejection::MissingTrust),
        Some(TRUST_PAIR) => {}
        Some(_) => return Err(SyncRejection::TrustMismatch),
    }
    if sync_medium(request) == SyncMedium::Other {
        return Err(SyncRejection::Medium);
    }
    match query {
        None => Ok(()),
        Some([]) => Err(SyncRejection::EmptyUpgrade),
        Some(_) => Err(SyncRejection::Upgrade),
    }
}

fn direct_device(own: &NetworkDevice) -> NetworkDevice {
    let mut device = own.clone();
    device
        .services
        .retain(|s| s.app() == "com.xiaomi.mirror" && s.name() == "cast");
    device.supported_medium = Some(MEDIUM_P2P);
    device.lan_ip = None;
    device.lan_port = None;
    device.wifi_ssid = None;
    device
}

#[derive(Debug, PartialEq, Eq)]
enum Exchange {
    Reply,
    Confirmed,
    Stop(SyncRejection),
    Ignore,
}

fn exchange(clear: &[u8], id: &str, short: &str, account: &str) -> Exchange {
    let Ok(payload) = NetworkingPayload::decode(clear) else {
        return Exchange::Stop(SyncRejection::InvalidDeviceMessage);
    };
    if payload.module != 0 {
        return Exchange::Ignore;
    }
    let Ok(envelope) = NetworkingEnvelope::decode(payload.body.as_slice()) else {
        return Exchange::Stop(SyncRejection::InvalidDeviceMessage);
    };
    let (device, action) = match (envelope.kind(), envelope.sync, envelope.reply) {
        (1, Some(sync), None) => (sync.device, Exchange::Reply),
        (2, None, Some(reply)) if reply.status() == 0 => (reply.device, Exchange::Confirmed),
        (2, None, Some(_)) => return Exchange::Stop(SyncRejection::PeerStatus),
        (1 | 2, _, _) => return Exchange::Stop(SyncRejection::InvalidDeviceMessage),
        _ => return Exchange::Ignore,
    };
    let Some(device) = device else {
        return Exchange::Stop(SyncRejection::InvalidDeviceMessage);
    };
    if device.full_id() != id.as_bytes()
        || device
            .short_id
            .as_deref()
            .is_some_and(|s| !s.eq_ignore_ascii_case(short))
    {
        return Exchange::Stop(SyncRejection::DeviceIdentity);
    }
    if desktop::availability(&device, 1, short, account) != Availability::Ready {
        return Exchange::Stop(SyncRejection::DeviceCapability);
    }
    action
}

impl PhysicalActor {
    fn direct_cast(&self) -> Option<(&Ticket, &LogicalConnection)> {
        let (ticket, full) = self.incoming_cast.as_ref()?.sync_owner()?;
        let cast = self.connections.get(&full)?;
        // Networking can arrive before SDK association, but never before Introduction ACK.
        (self.closing.is_none()
            && self.upgrade.is_none()
            && self.secondary_ready
            && self.physical_active(1)
            && self.link_kind_for(1) == LinkKind::Direct
            && self.secondary_route == Some((self.session.local_ip(), self.session.peer_ip()))
            && matches!(
                self.session.state(),
                SessionState::Active {
                    kind: LinkKind::Direct
                }
            )
            && *self.session.desktop_availability().borrow() == Availability::Ready
            && self.session.peer_device_id().is_some()
            && cast.service == CAST_SERVICE
            && cast.physical == 1
            && !cast.outgoing
            && !cast.closing
            && cast.trust == TRUST_PAIR
            && cast.auth.complete()
            && cast.service_responded
            && cast.phase == 3
            && cast.auth.peer_key.is_some()
            && cast.channel.as_ref().is_none_or(|ch| !ch.is_closed()))
        .then_some((ticket, cast))
    }

    pub(super) fn accept_cast_sync(
        &self,
        service: &str,
        trust: u32,
        full: u32,
        cached: Option<u64>,
    ) -> Option<Ticket> {
        if !eligible(service, trust, full, cached)
            || self.connections.values().any(|c| c.cast_sync.is_some())
        {
            return None;
        }
        let (ticket, _) = self.direct_cast()?;
        ticket.begin_sync();
        Some(ticket.clone())
    }

    fn sync_parent(&self, c: &LogicalConnection) -> Option<&LogicalConnection> {
        let (ticket, cast) = self.direct_cast()?;
        (c.cast_sync.as_ref()?.same(ticket)
            && !c.outgoing
            && !c.closing
            && c.physical == 1
            && c.service == NETWORKING
            && c.trust == TRUST_PAIR)
            .then_some(cast)
    }

    pub(super) fn cast_sync_authenticated(&self, c: &LogicalConnection) -> bool {
        c.auth.complete()
            && self
                .sync_parent(c)
                .is_some_and(|cast| c.auth.peer_key == cast.auth.peer_key)
    }

    pub(super) fn cast_sync_frame_allowed(
        &self,
        c: &LogicalConnection,
        body: &LogicalBody,
        encrypted: bool,
    ) -> bool {
        match body {
            LogicalBody::Close(_) => true,
            LogicalBody::Auth(_) => !c.auth.complete() && self.sync_parent(c).is_some(),
            LogicalBody::ServiceRequest { .. } => encrypted && self.cast_sync_authenticated(c),
            LogicalBody::Ack {
                upgrade: None,
                tunnel_port: None,
                ..
            } => encrypted && c.service_responded && self.cast_sync_authenticated(c),
            _ => false,
        }
    }

    pub(super) fn admit_cast_sync_request(
        &self,
        c: &LogicalConnection,
        request: &ServiceRequest,
        query: Option<&[u8]>,
    ) -> bool {
        let Some(owner) = &c.cast_sync else {
            return false;
        };
        if !self.cast_sync_authenticated(c) {
            owner.reject_sync(SyncRejection::Binding);
            return false;
        }
        owner.record_medium(sync_medium(request));
        if let Err(reason) = check_request(request, query) {
            owner.reject_sync(reason);
            return false;
        }
        owner.record_sync(DeviceSync::Accepted);
        true
    }

    pub(super) fn start_cast_sync(&mut self, c: &mut LogicalConnection) -> Result<()> {
        if c.phase != 3 {
            let sync = encode_networking_sync(1, &direct_device(&self.own_device));
            self.queue_on(c.physical, &network_transport(c, 0, &sync)?)?;
            c.phase = 3;
            if let Some(owner) = &c.cast_sync {
                owner.record_sync(DeviceSync::Sent);
            }
        }
        Ok(())
    }

    pub(super) fn receive_cast_sync(
        &mut self,
        c: &LogicalConnection,
        clear: &[u8],
        encrypted: bool,
    ) -> Result<()> {
        if !encrypted || !c.service_responded || !self.cast_sync_authenticated(c) {
            return Ok(());
        }
        let (Some(id), Some(owner)) = (self.session.peer_device_id(), c.cast_sync.as_ref()) else {
            return Ok(());
        };
        // Do not publish Networking events or update LAN identity, services, region or routing.
        match exchange(
            clear,
            id,
            &self.peer_short,
            &self.session.account().account_id(),
        ) {
            Exchange::Reply => {
                let reply = encode_networking_reply(0, 1, &direct_device(&self.own_device));
                self.queue_on(c.physical, &network_transport(c, 0, &reply)?)?;
                owner.record_sync(DeviceSync::Replied);
            }
            Exchange::Confirmed => owner.record_sync(DeviceSync::Confirmed),
            Exchange::Stop(reason) => {
                owner.reject_sync(reason);
                tracing::warn!(target: "session", "[desktop] Direct device sync not confirmed; stopping CAST");
                self.stop_unverified_cast();
            }
            Exchange::Ignore => {}
        }
        Ok(())
    }

    pub(super) fn close_cast_sync(&mut self, ticket: &Ticket) {
        let owned = self.connections.iter().find_map(|(&id, c)| {
            c.cast_sync
                .as_ref()
                .is_some_and(|owner| owner.same(ticket))
                .then_some(id)
        });
        if let Some(id) = owned
            && let Some(c) = self.connections.remove(&id)
            && !c.closing
            && self.physical_active(c.physical)
        {
            let _ = self.queue_on(c.physical, &close_frame(&c));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::messages::{device::device_service, lyra::make_service_request};

    fn phone() -> NetworkDevice {
        NetworkDevice {
            device_type: Some(1),
            full_id: Some(vec![b'A'; 64]),
            account_id: Some(b"test".to_vec()),
            services: vec![device_service(
                "com.xiaomi.mirror",
                "cast",
                vec![1, 0x4c, 0, 0x80],
            )],
            ..Default::default()
        }
    }

    #[test]
    fn only_pair_networking_can_share_the_direct_link() {
        for service in [
            CAST_SERVICE,
            "",
            "pcmanager:miLyraShareTransfer",
            "pcmanager:universalClipboard",
        ] {
            assert!(!eligible(service, TRUST_PAIR, 12, None));
        }
        assert!(!eligible(NETWORKING, 48, 12, None));
        assert!(!eligible(NETWORKING, TRUST_PAIR, 0, None));
        assert!(!eligible(NETWORKING, TRUST_PAIR, 12, Some(1)));
        for cached in [None, Some(6)] {
            assert!(eligible(NETWORKING, TRUST_PAIR, 12, cached));
        }
    }

    #[test]
    fn wlan_request_is_logical_and_never_an_upgrade_or_an_identity_grant() {
        use crate::protocol::messages::lyra::LogicalBody;
        use crate::session::MEDIUM_LAN;
        let mut request = make_service_request(NETWORKING.into(), vec![], TRUST_PAIR, 10000, None);
        for (medium, category) in [
            (None, SyncMedium::Omitted),
            (Some(MEDIUM_P2P), SyncMedium::Direct),
            (Some(MEDIUM_LAN), SyncMedium::Wlan),
        ] {
            request.medium = medium;
            let encoded = LogicalBody::ServiceRequest {
                request: request.clone(),
                upgrade_query: None,
            }
            .encode_inner();
            let LogicalBody::ServiceRequest {
                request,
                upgrade_query,
            } = LogicalBody::decode_inner(&encoded).unwrap()
            else {
                panic!()
            };
            assert_eq!(sync_medium(&request), category);
            assert_eq!(check_request(&request, upgrade_query.as_deref()), Ok(()));
            assert_eq!(
                check_request(&request, Some(&[])),
                Err(SyncRejection::EmptyUpgrade)
            );
            assert_eq!(
                check_request(&request, Some(&[1])),
                Err(SyncRejection::Upgrade)
            );
        }
        for medium in [0, 2, 0x100, 0x4000, MEDIUM_LAN | MEDIUM_P2P, u64::MAX] {
            request.medium = Some(medium);
            assert_eq!(check_request(&request, None), Err(SyncRejection::Medium));
        }
        request.medium = Some(MEDIUM_LAN);
        request.trust = None;
        assert_eq!(
            check_request(&request, None),
            Err(SyncRejection::MissingTrust)
        );
        for trust in [0, 48, u32::MAX] {
            request.trust = Some(trust);
            assert_eq!(
                check_request(&request, None),
                Err(SyncRejection::TrustMismatch)
            );
        }
        request.trust = Some(TRUST_PAIR);
        request.service = Some(CAST_SERVICE.into());
        assert_eq!(check_request(&request, None), Err(SyncRejection::Service));
    }

    #[test]
    fn direct_announcement_does_not_republish_lan_or_unrelated_services() {
        let mut own = phone();
        own.services
            .push(device_service("pcmanager", "universalClipboard", vec![1]));
        own.lan_ip = Some(b"test".to_vec());
        own.lan_port = Some(12345);
        own.wifi_ssid = Some(b"test".to_vec());
        let limited = direct_device(&own);
        assert_eq!(limited.services, own.services[..1]);
        assert_eq!(limited.supported_medium, Some(MEDIUM_P2P));
        assert!(
            limited.lan_ip.is_none() && limited.lan_port.is_none() && limited.wifi_ssid.is_none()
        );
        assert_eq!(own.services.len(), 2);
        assert!(own.lan_ip.is_some());
    }

    #[test]
    fn only_matching_device_sync_gets_a_reply_and_revocation_stops_cast() {
        let check = |module, body| {
            let data = NetworkingPayload { module, body }.encode();
            exchange(&data, &"A".repeat(64), "AAAAAAAA", "test")
        };
        let mut device = phone();
        assert_eq!(
            check(0, encode_networking_sync(1, &device)),
            Exchange::Reply
        );
        assert_eq!(
            check(1, encode_networking_sync(1, &device)),
            Exchange::Ignore
        );
        assert_eq!(
            check(0, encode_networking_reply(0, 1, &device)),
            Exchange::Confirmed
        );
        assert_eq!(
            check(0, encode_networking_reply(1, 1, &device)),
            Exchange::Stop(SyncRejection::PeerStatus)
        );
        assert_eq!(
            check(0, vec![0xff]),
            Exchange::Stop(SyncRejection::InvalidDeviceMessage)
        );
        let mut both =
            NetworkingEnvelope::decode(encode_networking_sync(1, &device).as_slice()).unwrap();
        both.reply = Some(Default::default());
        assert_eq!(
            check(0, both.encode_to_vec()),
            Exchange::Stop(SyncRejection::InvalidDeviceMessage)
        );
        device.full_id.as_mut().unwrap()[63] = b'B';
        assert_eq!(
            check(0, encode_networking_sync(1, &device)),
            Exchange::Stop(SyncRejection::DeviceIdentity)
        );
        let mut changed = phone();
        changed.account_id = None;
        assert_eq!(
            check(0, encode_networking_reply(0, 1, &changed)),
            Exchange::Stop(SyncRejection::DeviceCapability)
        );
        let mut off = phone();
        off.services[0].data.as_mut().unwrap()[1] = 0x0c;
        assert_eq!(
            check(0, encode_networking_sync(1, &off)),
            Exchange::Stop(SyncRejection::DeviceCapability)
        );
    }
}
