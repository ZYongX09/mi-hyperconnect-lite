//! Explicit, bounded main-screen negotiation. No automatic start or media capture.
use crate::{
    LinkKind, Session,
    common::epoch_ms,
    protocol::{
        messages::{
            device::NetworkDevice,
            mirror::{
                FrameDecoder,
                desktop::{self, Event},
            },
        },
        service::CAST,
    },
    session::{ChannelEvent, SessionEvent, SessionState},
    transport::{net_bypass, p2p_win},
};
use serde::{Deserialize, Serialize};
use std::{net::Ipv4Addr, time::Duration};
use tokio::{sync::broadcast, time::timeout};

#[cfg(test)]
mod tests;
mod wfd;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    #[default]
    Unavailable,
    SwitchOff,
    Unsupported,
    Ready,
}

pub(crate) fn availability(
    device: &NetworkDevice,
    peer_type: u32,
    short: &str,
    account_id: &str,
) -> Availability {
    let id = device.full_id();
    if peer_type != 1
        || device.device_type() != 1
        || short.len() != 8
        || id.len() != 64
        || !id.iter().all(u8::is_ascii_hexdigit)
        || !id[..8].eq_ignore_ascii_case(short.as_bytes())
        || !device
            .account_id()
            .eq_ignore_ascii_case(account_id.as_bytes())
    {
        return Availability::Unavailable;
    }
    let mut advertised = device
        .services
        .iter()
        .filter(|s| s.app() == "com.xiaomi.mirror" && s.name() == "cast");
    let Some(service) = advertised.next() else {
        return Availability::Unavailable;
    };
    if advertised.next().is_some() || service.status.is_some_and(|s| s != 1) {
        return Availability::Unavailable;
    }
    let [_, state, _, features, ..] = service.data() else {
        return Availability::Unsupported;
    };
    if state & 0x40 == 0 {
        Availability::SwitchOff
    } else if state & 0x0c != 0x0c || features & 0x80 == 0 {
        Availability::Unsupported
    } else {
        Availability::Ready
    }
}

/// Only these coarse results may leave the daemon. No identifiers, ports, raw
/// phone messages, protection parameters or screen contents are serialized.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    NoPhone,
    MultiplePhones,
    Busy,
    Capability(Availability),
    ChannelFailed,
    ChannelClosed,
    NoResponse,
    WaitingPermission,
    PermissionDenied,
    Locked,
    Private,
    Hidden,
    InvalidResponse,
    MediaUnreachable,
    NotWfd,
    WfdOptions { media_parameters: bool },
    CleanupUnconfirmed,
}

pub fn status(session: &Session) -> Availability {
    if !matches!(
        session.state(),
        SessionState::Active {
            kind: LinkKind::Lan
        }
    ) || session.is_closed()
        || session.peer_device_id().is_none()
        || p2p_win::is_p2p_busy()
    {
        return Availability::Unavailable;
    }
    *session.desktop_availability().borrow()
}

#[derive(Clone, Copy, Default)]
struct Control {
    waiting: bool,
    created: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    SizeReceipt,
    CheckPort(u16, bool),
    End(Outcome),
}

impl Control {
    fn apply(&mut self, event: Event) -> Step {
        match event {
            Event::Permission(4 | 5) => Step::End(Outcome::PermissionDenied),
            Event::Permission(1 | 1000) => {
                self.waiting = true;
                if self.created {
                    Step::End(Outcome::WaitingPermission)
                } else {
                    Step::Wait
                }
            }
            Event::Permission(0 | 2 | 3) | Event::Handshake | Event::Other => Step::Wait,
            Event::Permission(_) => Step::End(Outcome::InvalidResponse),
            Event::Locked => Step::End(Outcome::Locked),
            Event::Private => Step::End(Outcome::Private),
            Event::Disconnected => Step::End(Outcome::ChannelClosed),
            Event::Hidden => Step::End(Outcome::Hidden),
            Event::SizeChanged if self.created => Step::SizeReceipt,
            Event::SizeChanged => Step::Wait,
            Event::Created {
                port,
                media_parameters,
                ..
            } => {
                if self.created {
                    return Step::End(Outcome::InvalidResponse);
                }
                self.created = true;
                Step::CheckPort(port, media_parameters)
            }
        }
    }
}

fn same_lan(local: Ipv4Addr, peer: Ipv4Addr) -> bool {
    local.is_private()
        && peer.is_private()
        && local != peer
        && peer.octets()[..3] != [192, 168, 49]
        && crate::discovery::find_local_ip_in_subnet(peer, Some(local))
            .ok()
            .flatten()
            == Some(local)
        && if_addrs::get_if_addrs()
            .is_ok_and(|interfaces| !interfaces.iter().any(|i| i.ip() == peer))
}

async fn check_port(local: Ipv4Addr, peer: Ipv4Addr, port: u16, media_parameters: bool) -> Outcome {
    if !same_lan(local, peer) || p2p_win::is_p2p_busy() {
        return Outcome::MediaUnreachable;
    }
    let Ok(socket) = net_bypass::bind_tcp_to_local(local) else {
        return Outcome::MediaUnreachable;
    };
    let Ok(mut stream) = socket.connect((peer, port).into()).await else {
        return Outcome::MediaUnreachable;
    };
    if !matches!(stream.local_addr(), Ok(addr) if addr.ip() == local)
        || !matches!(stream.peer_addr(), Ok(addr) if addr.ip() == peer && addr.port() == port)
    {
        return Outcome::MediaUnreachable;
    }
    // The source speaks first. No negotiation response or media data is sent by this probe.
    match wfd::source_options(&mut stream).await {
        Ok(()) => Outcome::WfdOptions { media_parameters },
        Err(_) => Outcome::NotWfd,
    }
}

async fn negotiate<F, Fut, A, Ack>(
    incoming: &mut broadcast::Receiver<ChannelEvent>,
    check: F,
    acknowledge_size: A,
    control: &mut Control,
) -> Outcome
where
    F: Fn(u16, bool) -> Fut,
    Fut: Future<Output = Outcome>,
    A: Fn() -> Ack,
    Ack: Future<Output = crate::Result<()>>,
{
    let mut decoder = FrameDecoder::default();
    let mut checking = None;
    let mut remaining = 1024 * 1024usize;
    let mut frames_left = 256;
    loop {
        let packet = tokio::select! {
            biased;
            packet = incoming.recv() => packet,
            result = async {
                match &mut checking {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            } => return result,
        };
        let Ok(ChannelEvent::Data(bytes)) = packet else {
            return Outcome::ChannelClosed;
        };
        let Some(left) = remaining.checked_sub(bytes.len()) else {
            return Outcome::InvalidResponse;
        };
        remaining = left;
        let Ok(frames) = decoder.feed_bounded(&bytes, 256 * 1024, frames_left) else {
            return Outcome::InvalidResponse;
        };
        frames_left -= frames.len();
        for frame in frames {
            let Ok(event) = desktop::decode(frame.message_type, &frame.payload) else {
                return Outcome::InvalidResponse;
            };
            match control.apply(event) {
                Step::Wait => {}
                Step::End(result) => return result,
                Step::SizeReceipt => {
                    if acknowledge_size().await.is_err() {
                        return Outcome::ChannelClosed;
                    }
                }
                Step::CheckPort(port, parameters) => {
                    let greeting = check(port, parameters);
                    checking = Some(Box::pin(async move {
                        timeout(Duration::from_secs(5), greeting)
                            .await
                            .unwrap_or(Outcome::MediaUnreachable)
                    }));
                }
            }
        }
    }
}

/// Runs only on an existing authenticated phone session. The caller owns the
/// cancellation signal; changing account or losing the IPC client ends the probe.
pub async fn probe(session: &Session, cancelled: impl Future<Output = ()>) -> Outcome {
    let gate = session.extension::<tokio::sync::Mutex<()>>();
    let Ok(_owner) = gate.try_lock() else {
        return Outcome::Busy;
    };
    let available = status(session);
    if available != Availability::Ready {
        return Outcome::Capability(available);
    }
    let local = session.local_ip();
    let peer = session.peer_ip();
    if !same_lan(local, peer) {
        return Outcome::MediaUnreachable;
    }
    let mut updates = session.desktop_availability();
    if *updates.borrow_and_update() != Availability::Ready {
        return Outcome::ChannelClosed;
    }
    let mut events = session.events();
    let stop = async {
        tokio::select! {
            _ = cancelled => {},
            _ = updates.changed() => {},
            _ = async {
                loop {
                    match events.recv().await {
                        Ok(SessionEvent::Disconnected(_) | SessionEvent::State(_)) | Err(_) => break,
                        _ => {}
                    }
                }
            } => {},
        }
    };
    tokio::pin!(stop);
    let channel = tokio::select! {
        biased;
        _ = &mut stop => return Outcome::ChannelClosed,
        result = timeout(Duration::from_secs(12), session.open_cast()) => match result {
            Ok(Ok(c)) => c,
            _ => return Outcome::ChannelFailed,
        },
    };
    let mut incoming = channel.subscribe();
    let mut requested = false;
    let mut control = Control::default();
    let result = if channel.service() != CAST
        || channel.link_kind() != LinkKind::Lan
        || channel.local_ip() != local
        || channel.peer_ip() != peer
        || status(session) != Availability::Ready
        || !incoming.is_empty()
    {
        Outcome::Busy
    } else {
        tokio::select! {
            biased;
            _ = &mut stop => Outcome::ChannelClosed,
            result = timeout(Duration::from_secs(25), async {
                requested = true;
                if channel.send(&desktop::open(epoch_ms())).await.is_err() { return Outcome::ChannelFailed; }
                negotiate(
                    &mut incoming,
                    |p, params| check_port(local, peer, p, params),
                    || async { channel.send(&desktop::size_receipt()).await },
                    &mut control,
                ).await
            }) => match result {
                Ok(result) => result,
                Err(_) if control.waiting => Outcome::WaitingPermission,
                Err(_) => Outcome::NoResponse,
            }
        }
    };
    drop(incoming);
    let cleanup = async {
        if requested && !channel.is_closed() {
            let _ = timeout(
                Duration::from_secs(1),
                channel.send(&desktop::close(epoch_ms())),
            )
            .await;
        }
        channel.close().await?;
        session.retire_idle_cast(&channel).await
    };
    if !matches!(timeout(Duration::from_secs(4), cleanup).await, Ok(Ok(()))) {
        return Outcome::CleanupUnconfirmed;
    }
    result
}
