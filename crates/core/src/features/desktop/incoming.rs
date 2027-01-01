//! Phone-initiated screens never claim an old SDK channel. Passive reception,
//! app handoff and a local main-screen request are separate permissions.
use super::{
    Availability, Control, ControlTrace, DesktopGate, Mode, Outcome, Reception, Report,
    ScreenClose, close_screen, connect_media, desktop, negotiate_with_relay, relay, same_lan, show,
    status,
};
use crate::{
    LinkKind, Session,
    protocol::service::CAST,
    session::{
        Channel, SessionEvent, SessionState,
        incoming_cast::{Listener, Notice, desktop_lease},
    },
    transport::p2p_win::{CastLink, CastRoute},
};
use std::{fs::File, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::time::timeout;

pub(super) use crate::session::incoming_cast::Policy;

/// Negotiate one group offer on the current authenticated LAN without joining it.
pub async fn inspect_group(session: &Session, cancelled: impl Future<Output = ()>) -> Report {
    receive_once(session, cancelled, false, Policy::InspectGroup).await
}

pub async fn receive(
    session: &Session,
    cancelled: impl Future<Output = ()>,
    display: bool,
) -> Report {
    receive_once(session, cancelled, display, Policy::Lan).await
}

/// Allow a temporary phone-hosted Wi-Fi group for this one new request only.
pub async fn receive_direct(
    session: &Session,
    cancelled: impl Future<Output = ()>,
    display: bool,
) -> Report {
    receive_once(session, cancelled, display, Policy::AllowDirect).await
}

/// Explicit, single-use app handoff on the initiating phone's Direct channel.
pub async fn relay_direct(session: &Session, cancelled: impl Future<Output = ()>) -> Report {
    request_direct(session, cancelled, relay::Request::App).await
}

/// A local main-screen request restricted to a fresh phone-initiated Direct channel.
pub async fn main_direct(session: &Session, cancelled: impl Future<Output = ()>) -> Report {
    request_direct(session, cancelled, relay::Request::Main).await
}

async fn request_direct(
    session: &Session,
    cancelled: impl Future<Output = ()>,
    request: relay::Request,
) -> Report {
    run(
        session,
        async {
            cancelled.await;
            Outcome::ChannelClosed
        },
        Mode::Inspect,
        Policy::AllowDirect,
        Some(request),
    )
    .await
}

async fn receive_once(
    session: &Session,
    cancelled: impl Future<Output = ()>,
    display: bool,
    policy: Policy,
) -> Report {
    if display {
        return show(session, cancelled, Some(policy)).await;
    }
    run(
        session,
        async {
            cancelled.await;
            Outcome::ChannelClosed
        },
        Mode::Inspect,
        policy,
        None,
    )
    .await
}

struct Receiver {
    lan: (Ipv4Addr, Ipv4Addr),
    exclusive: Option<Arc<File>>,
    link: Option<CastLink>,
    route: Option<CastRoute>,
    reception: Reception,
}

impl Receiver {
    fn valid(&self, session: &Session) -> bool {
        if let Some(route) = &self.route {
            return route.valid(session);
        }
        self.link.is_none()
            && status(session) == Availability::Ready
            && (session.local_ip(), session.peer_ip()) == self.lan
            && same_lan(self.lan.0, self.lan.1)
    }

    async fn wait_channel(
        &mut self,
        session: &Session,
        listener: &mut Listener,
    ) -> Result<Channel, Outcome> {
        let kind = match timeout(Duration::from_secs(60), listener.next()).await {
            Err(_) => return Err(Outcome::NoIncoming),
            Ok(Some(Notice::Failed(e))) => return Err(e),
            Ok(Some(Notice::Accepted(kind))) => kind,
            _ => return Err(Outcome::ChannelClosed),
        };
        self.reception = match kind {
            LinkKind::Direct => Reception::DirectAccepted,
            LinkKind::Lan => Reception::LanAccepted,
            LinkKind::Ble => return Err(Outcome::InvalidResponse),
        };
        if kind == LinkKind::Direct {
            let (direct, offer) = match timeout(Duration::from_secs(10), listener.next()).await {
                Ok(Some(Notice::GroupChecked {
                    server_id,
                    group_address,
                    static_hint,
                })) => {
                    return Err(Outcome::GroupChecked {
                        server_id_present: server_id,
                        group_address_present: group_address,
                        static_hint,
                    });
                }
                Ok(Some(Notice::Offer(direct, offer))) => (direct, offer),
                Ok(Some(Notice::Failed(e))) => return Err(e),
                Ok(None) => return Err(Outcome::ChannelClosed),
                _ => return Err(Outcome::DirectOfferMissing),
            };
            if !self.valid(session) {
                return Err(Outcome::ChannelClosed);
            }
            let exclusive = self.exclusive.clone().ok_or(Outcome::DirectRequired)?;
            self.reception = Reception::DirectJoining;
            let link =
                self.link
                    .insert(CastLink::start(session.clone(), direct, *offer, exclusive));
            self.route = Some(
                timeout(Duration::from_secs(27), link.route())
                    .await
                    .map_err(|_| Outcome::DirectFailed)??,
            );
            self.reception = Reception::DirectAttached;
        }
        match timeout(Duration::from_secs(15), listener.next()).await {
            Ok(Some(Notice::Ready(channel))) if channel.link_kind() == kind => Ok(channel),
            Ok(Some(Notice::Failed(e))) => Err(e),
            Ok(None) => Err(Outcome::ChannelClosed),
            _ => Err(Outcome::AssociationFailed),
        }
    }

    async fn finish(
        self,
        session: &Session,
        listener: Listener,
        close: ScreenClose,
        outcome: Outcome,
        controls: ControlTrace,
    ) -> Report {
        let (retirement, sync, sync_details) = listener.finish(session).await;
        let restore_unconfirmed = match self.link {
            Some(link) => !link.finish().await,
            None => false,
        };
        Report {
            outcome,
            reception: Some(self.reception),
            sync,
            sync_details,
            controls,
            close,
            retirement,
            restore_unconfirmed,
        }
    }
}

fn permitted_transition(allow_direct: bool, state: &SessionState) -> bool {
    allow_direct
        && matches!(
            state,
            SessionState::Migrating {
                from: LinkKind::Lan,
                to: LinkKind::Direct
            } | SessionState::Active {
                kind: LinkKind::Direct
            }
        )
}

pub(super) async fn run(
    session: &Session,
    cancelled: impl Future<Output = Outcome>,
    mode: Mode,
    policy: Policy,
    request: Option<relay::Request>,
) -> Report {
    let gate = session.extension::<DesktopGate>();
    let Ok(_owner) = gate.0.try_lock() else {
        return Outcome::Busy.into();
    };
    let mut updates = session.desktop_availability();
    let mut events = session.events();
    let available = status(session);
    if available != Availability::Ready {
        return Outcome::Capability(available).into();
    }
    let allow_direct = matches!(policy, Policy::AllowDirect);
    let reservation = if policy != Policy::Lan {
        match desktop_lease() {
            Ok(lease) => Some(Arc::new(lease)),
            Err(e) => return e.into(),
        }
    } else {
        None
    };
    let mut receiver = Receiver {
        lan: (session.local_ip(), session.peer_ip()),
        // The notification-only policy never holds the capability to start CastLink.
        exclusive: if allow_direct {
            reservation.clone()
        } else {
            None
        },
        link: None,
        route: None,
        reception: Reception::Listening,
    };
    if !receiver.valid(session) {
        return Outcome::MediaUnreachable.into();
    }
    let mut stop = Box::pin(async move {
        tokio::pin!(cancelled);
        loop {
            tokio::select! {
                biased;
                result = &mut cancelled => return result,
                _ = updates.changed() => break,
                event = events.recv() => match event {
                    Ok(SessionEvent::State(state)) if !permitted_transition(allow_direct, &state) => break,
                    Ok(SessionEvent::Disconnected(_)) | Err(_) => break,
                    _ => {}
                },
            }
        }
        Outcome::ChannelClosed
    });
    let mut listener = tokio::select! {
        biased;
        result = &mut stop => return result.into(),
        armed = Listener::arm(session, policy) => match armed {
            Ok(listener) => listener,
            Err(e) => return e.into(),
        },
    };
    let mut control = Control {
        incoming: true,
        ..Default::default()
    };
    let mut active = None;
    let result = tokio::select! {
        biased;
        result = &mut stop => result,
        result = async {
            let channel = match receiver.wait_channel(session, &mut listener).await {
                Ok(_) if policy == Policy::InspectGroup => return Outcome::InvalidResponse,
                Ok(channel) => channel,
                Err(e) => return e,
            };
            if request.is_some() && (!allow_direct || channel.link_kind() != LinkKind::Direct || receiver.route.is_none()) {
                return Outcome::RelayNeedsDirect;
            }
            let local = channel.local_ip();
            let peer = channel.peer_ip();
            if channel.is_closed() || channel.service() != CAST || local != session.local_ip()
                || peer != session.peer_ip() || !receiver.valid(session) {
                return Outcome::ChannelClosed;
            }
            receiver.reception = if channel.link_kind() == LinkKind::Direct {
                Reception::DirectReady
            } else {
                Reception::LanReady
            };
            let channel = &*active.insert(channel);
            let mut incoming = channel.subscribe();
            let receiver = &receiver;
            let send = |data: &[u8]| {
                anyhow::ensure!(receiver.valid(session) && !channel.is_closed()
                    && channel.service() == CAST && channel.link_kind() == LinkKind::Direct
                    && session.peer_ip() == peer && session.local_ip() == local
                    && *session.desktop_availability().borrow() == Availability::Ready,
                    "inactive Direct receiver");
                channel.try_send_tracked(data)
            };
            let target = request.map(|request| relay::Target {
                request,
                updates: listener.sync_updates(),
                send: &send,
            });
            tokio::select! {
                biased;
                _ = async {
                    while !channel.is_closed() && receiver.valid(session) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                } => Outcome::ChannelClosed,
                result = negotiate_with_relay(&mut incoming, |port, params| async move {
                    if !receiver.valid(session) { return Outcome::MediaUnreachable; }
                    connect_media(local, peer, port, params, mode).await
                }, || channel.try_send(&desktop::size_receipt()), &mut control, target) => result,
            }
        } => result,
    };
    drop(stop);
    let close = close_screen(active.as_ref(), control.needs_close()).await;
    receiver
        .finish(session, listener, close, result, control.trace)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        features::desktop::{Greeting, negotiate},
        protocol::messages::mirror::{desktop::MediaParameters, frame},
        session::ChannelEvent,
    };
    use tokio::sync::broadcast;

    #[test]
    fn only_the_opt_in_listener_tolerates_a_single_lan_to_direct_handoff() {
        for state in [
            SessionState::Migrating {
                from: LinkKind::Lan,
                to: LinkKind::Direct,
            },
            SessionState::Active {
                kind: LinkKind::Direct,
            },
        ] {
            assert!(!permitted_transition(false, &state));
            assert!(permitted_transition(true, &state));
        }
        for state in [
            SessionState::Migrating {
                from: LinkKind::Ble,
                to: LinkKind::Direct,
            },
            SessionState::Active {
                kind: LinkKind::Lan,
            },
            SessionState::Closed,
        ] {
            assert!(!permitted_transition(true, &state));
        }
    }

    #[tokio::test]
    async fn only_new_main_screen_can_start_media_and_no_open_is_sent() {
        let create = frame(5, &[40, 0xc4, 0x38, 48, 1, 56, 2]);
        for (payload, expected) in [
            (frame(5, &[16, 1]), Outcome::OtherScreen),
            (frame(5, &[80, 6]), Outcome::OtherScreen),
            (frame(5, &[80, 7]), Outcome::OtherScreen),
            (
                [frame(56, &[24, 1]), create.clone()].concat(),
                Outcome::WaitingPermission,
            ),
            (
                [create.clone(), frame(15, &[8, 4, 48, 1])].concat(),
                Outcome::Private,
            ),
            (
                [frame(5, &[24, 12]), frame(1, &[]), create].concat(),
                Outcome::WfdOptions {
                    media_parameters: MediaParameters::Absent,
                    greeting: Greeting::Standard,
                },
            ),
        ] {
            let (tx, mut rx) = broadcast::channel(8);
            tx.send(ChannelEvent::Data(payload)).unwrap();
            let mut control = Control {
                incoming: true,
                ..Default::default()
            };
            let result = negotiate(
                &mut rx,
                |port, media_parameters| async move {
                    assert_eq!(port, 7236);
                    Outcome::WfdOptions {
                        media_parameters,
                        greeting: Greeting::Standard,
                    }
                },
                || panic!("no reply before a resize"),
                &mut control,
            )
            .await;
            assert_eq!(result, expected);
        }
    }
}
