//! Opt-in main screen. No automatic connection, input injection or recording.
use crate::{
    LinkKind, Session,
    common::epoch_ms,
    protocol::{
        messages::{
            device::NetworkDevice,
            mirror::{
                FrameDecoder,
                desktop::{self, Event, MediaParameters},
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

#[cfg(target_os = "linux")]
mod incoming;
#[cfg(target_os = "linux")]
pub use incoming::{inspect_group, main_direct, receive, receive_direct, relay_direct};
#[cfg(target_os = "linux")]
mod player;
mod relay;
mod report;
pub use report::{
    ControlTrace, DeviceSync, Reception, RelayStatus, Report, Retirement, ScreenClose, SyncDetails,
    SyncFrame, SyncMedium, SyncModules, SyncRejection,
};
#[cfg(any(target_os = "linux", test))]
mod rtp;
mod rtsp;
#[cfg(any(target_os = "linux", test))]
mod sink;
#[cfg(test)]
mod tests;
mod wfd;
pub use rtsp::Authentication;
pub use wfd::Greeting;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Availability {
    #[default]
    Unavailable,
    RestoringLan,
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
        || account_id.is_empty()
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

/// Categories in the source's M3 question, not the transport it will select.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub tcp_video: bool,
    pub multi: bool,
    pub mpt: bool,
    pub protection: bool,
    pub secure_window: bool,
    pub control: bool,
    pub other: bool,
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
    NoIncoming,
    AssociationFailed,
    DirectRequired,
    GroupNotRequested,
    GroupChecked {
        server_id_present: bool,
        group_address_present: bool,
        static_hint: bool,
    },
    DirectRejected(crate::protocol::messages::upgrade::DirectRejection),
    DirectUnavailable,
    DirectOfferMissing,
    DirectPrepareFailed,
    DirectActivationFailed,
    DirectAssociationFailed,
    DirectWifiAuthFailed,
    DirectDhcpFailed,
    DirectAddressFailed,
    DirectAttachFailed,
    DirectFailed,
    RestoreUnconfirmed,
    OtherScreen,
    PrepareOnly,
    NoResponse,
    HandshakeOnly,
    ControlOnly,
    RelayEnded,
    RelayNeedsDirect,
    RelayFailed,
    AppLocked,
    WaitingPermission,
    PermissionDenied,
    Locked,
    Private,
    Hidden,
    InvalidResponse,
    MediaUnreachable,
    NotWfd,
    WfdOptions {
        media_parameters: MediaParameters,
        greeting: Greeting,
    },
    GreetingFailed {
        media_parameters: MediaParameters,
        timed_out: bool,
    },
    MediaAuthentication(Authentication),
    WfdQuery {
        media_parameters: MediaParameters,
        offer: Offer,
    },
    NonEmptyParameters,
    ParametersChanged(MediaParameters),
    UnsupportedQuery,
    UnsupportedSelection,
    UnsupportedTransport,
    UnsupportedProfile,
    PlayerMissing,
    PlayerFailed,
    Displayed,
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
    #[cfg(target_os = "linux")]
    if session.desktop_awaiting_lan() {
        return Availability::RestoringLan;
    }
    *session.desktop_availability().borrow()
}

#[derive(Clone, Copy, Default)]
struct Control {
    waiting: bool,
    created: bool,
    incoming: bool,
    prepared: bool,
    handshake: bool,
    other_control: bool,
    trace: ControlTrace,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    SizeReceipt,
    CheckPort(u16, MediaParameters),
    End(Outcome),
}

impl Control {
    #[cfg(any(target_os = "linux", test))]
    fn needs_close(&self) -> bool {
        self.created
            || matches!(
                self.trace.relay,
                Some(RelayStatus::OpenQueued | RelayStatus::MainQueued)
            )
    }

    fn timed_out(&self, incomplete: bool) -> Outcome {
        if self.waiting {
            Outcome::WaitingPermission
        } else if incomplete {
            Outcome::InvalidResponse
        } else if self.prepared {
            Outcome::PrepareOnly
        } else if self.other_control {
            Outcome::ControlOnly
        } else if self.handshake {
            Outcome::HandshakeOnly
        } else {
            Outcome::NoResponse
        }
    }

    fn apply(&mut self, event: Event) -> Step {
        match event {
            Event::Handshake => self.handshake = true,
            _ => self.other_control = true,
        }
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
            Event::Prepare => {
                self.prepared = true;
                Step::Wait
            }
            Event::OtherScreen if self.incoming => Step::End(Outcome::OtherScreen),
            Event::Permission(0 | 2 | 3) | Event::Handshake | Event::Other | Event::OtherScreen => {
                Step::Wait
            }
            Event::Permission(_) => Step::End(Outcome::InvalidResponse),
            Event::Locked => Step::End(Outcome::Locked),
            Event::Private => Step::End(Outcome::Private),
            Event::Disconnected => Step::End(Outcome::ChannelClosed),
            Event::Hidden => Step::End(Outcome::Hidden),
            Event::MediaParametersChanged(shape) => Step::End(Outcome::ParametersChanged(shape)),
            Event::Created { .. } if self.waiting => Step::End(Outcome::WaitingPermission),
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

enum Mode {
    Probe,
    #[cfg(target_os = "linux")]
    Inspect,
    #[cfg(target_os = "linux")]
    View(player::Player),
}

async fn media(
    local: Ipv4Addr,
    peer: Ipv4Addr,
    port: u16,
    media_parameters: MediaParameters,
    mode: Mode,
) -> Outcome {
    if !same_lan(local, peer) || p2p_win::is_p2p_busy() {
        return Outcome::MediaUnreachable;
    }
    connect_media(local, peer, port, media_parameters, mode).await
}

async fn connect_media(
    local: Ipv4Addr,
    peer: Ipv4Addr,
    port: u16,
    media_parameters: MediaParameters,
    mode: Mode,
) -> Outcome {
    // An opaque creation parameter can require media authentication. Do not answer
    // even standard-looking OPTIONS in this case, and never connect a viewer.
    #[cfg(target_os = "linux")]
    let mode = match mode {
        Mode::View(_) if media_parameters == MediaParameters::NonEmpty => {
            return Outcome::NonEmptyParameters;
        }
        Mode::Inspect if media_parameters == MediaParameters::NonEmpty => Mode::Probe,
        mode => mode,
    };
    let Ok(socket) = net_bypass::bind_tcp_to_local(local) else {
        return Outcome::MediaUnreachable;
    };
    let Ok(Ok(mut stream)) =
        timeout(Duration::from_secs(4), socket.connect((peer, port).into())).await
    else {
        return Outcome::MediaUnreachable;
    };
    if !matches!(stream.local_addr(), Ok(addr) if addr.ip() == local)
        || !matches!(stream.peer_addr(), Ok(addr) if addr.ip() == peer && addr.port() == port)
    {
        return Outcome::MediaUnreachable;
    }
    #[cfg(target_os = "linux")]
    match mode {
        Mode::Probe => {}
        Mode::Inspect => {
            let (read, mut write) = stream.split();
            let mut read = tokio::io::BufReader::new(read);
            return match timeout(
                Duration::from_secs(12),
                sink::inspect(&mut read, &mut write),
            )
            .await
            {
                Ok(Ok(offer)) => Outcome::WfdQuery {
                    media_parameters,
                    offer,
                },
                Ok(Err(e)) => e,
                Err(_) => Outcome::MediaUnreachable,
            };
        }
        Mode::View(player) => return player.show(stream, peer).await,
    }
    match timeout(Duration::from_secs(5), wfd::source_options(&mut stream)).await {
        Ok(Ok(greeting)) => Outcome::WfdOptions {
            media_parameters,
            greeting,
        },
        Ok(Err(_)) => Outcome::GreetingFailed {
            media_parameters,
            timed_out: false,
        },
        Err(_) => Outcome::GreetingFailed {
            media_parameters,
            timed_out: true,
        },
    }
}

async fn negotiate<F, Fut>(
    incoming: &mut broadcast::Receiver<ChannelEvent>,
    check: F,
    acknowledge_size: impl Fn() -> crate::Result<()>,
    control: &mut Control,
) -> Outcome
where
    F: FnOnce(u16, MediaParameters) -> Fut,
    Fut: Future<Output = Outcome>,
{
    negotiate_with_relay(incoming, check, acknowledge_size, control, None).await
}

async fn negotiate_with_relay<F, Fut>(
    incoming: &mut broadcast::Receiver<ChannelEvent>,
    check: F,
    acknowledge_size: impl Fn() -> crate::Result<()>,
    control: &mut Control,
    target: Option<relay::Target<'_>>,
) -> Outcome
where
    F: FnOnce(u16, MediaParameters) -> Fut,
    Fut: Future<Output = Outcome>,
{
    use tokio::time::{Instant, sleep};
    let mut responder = relay::Responder::new(target);
    const BYTES: usize = 1024 * 1024;
    const FRAMES: usize = 256;
    let mut decoder = FrameDecoder::default();
    let mut checking = None;
    let mut start = Some(check);
    let deadline = sleep(Duration::from_secs(25));
    let partial = sleep(Duration::ZERO);
    tokio::pin!(deadline, partial);
    let mut window = Instant::now();
    let mut remaining = BYTES;
    let mut frames_left = FRAMES;
    loop {
        // A fragmented message following ON_CREATE may already revoke access.
        let incomplete = decoder.has_partial_frame();
        let packet = tokio::select! {
            biased;
            _ = &mut deadline, if !control.created => return control.timed_out(incomplete),
            _ = &mut partial, if incomplete => return Outcome::InvalidResponse,
            packet = incoming.recv() => packet,
            ready = responder.ready(), if responder.pending() && !incomplete => {
                if let Err(reason) = ready.and_then(|()| responder.enqueue(control)) {
                    responder.cancel(control);
                    return reason;
                }
                continue;
            }
            result = async {
                match &mut checking {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            }, if !incomplete => return result,
        };
        let Ok(ChannelEvent::Data(bytes)) = packet else {
            return Outcome::ChannelClosed;
        };
        if control.created && window.elapsed() >= Duration::from_secs(5) {
            window = Instant::now();
            remaining = BYTES;
            frames_left = FRAMES;
        }
        if bytes.is_empty() || bytes.len() > remaining {
            return Outcome::InvalidResponse;
        }
        remaining -= bytes.len();
        let Ok(frames) = decoder.feed_bounded(&bytes, 256 * 1024, frames_left) else {
            return Outcome::InvalidResponse;
        };
        if decoder.has_partial_frame() && (!incomplete || !frames.is_empty()) {
            partial
                .as_mut()
                .reset(Instant::now() + Duration::from_secs(2));
        }
        frames_left -= frames.len();
        for frame in frames {
            let Ok((event, kind)) = desktop::decode_observed(frame.message_type, &frame.payload)
            else {
                return Outcome::InvalidResponse;
            };
            if !control.created {
                control.trace.observe(kind);
            }
            if let Err(reason) = responder.observe(control, kind, &frame.payload) {
                responder.cancel(control);
                return reason;
            }
            match control.apply(event) {
                Step::Wait if control.waiting => responder.cancel(control),
                Step::Wait => {}
                Step::End(result) => {
                    responder.cancel(control);
                    return result;
                }
                Step::SizeReceipt => {
                    // A full send queue must not block a queued lock or revocation.
                    if acknowledge_size().is_err() {
                        return Outcome::ChannelClosed;
                    }
                }
                Step::CheckPort(port, parameters) => {
                    responder.cancel(control);
                    let Some(begin) = start.take() else {
                        return Outcome::InvalidResponse;
                    };
                    checking = Some(Box::pin(begin(port, parameters)));
                }
            }
        }
    }
}

/// Runs only on an existing authenticated phone session. The caller owns the
/// cancellation signal; changing account or losing the IPC client ends the probe.
pub async fn probe(session: &Session, cancelled: impl Future<Output = ()>) -> Report {
    run(
        session,
        async {
            cancelled.await;
            Outcome::ChannelClosed
        },
        Mode::Probe,
    )
    .await
}

/// Stop at the source's first query, or read only its greeting for opaque media configurations.
#[cfg(target_os = "linux")]
pub async fn inspect(session: &Session, cancelled: impl Future<Output = ()>) -> Report {
    run(
        session,
        async {
            cancelled.await;
            Outcome::ChannelClosed
        },
        Mode::Inspect,
    )
    .await
}

#[cfg(target_os = "linux")]
pub async fn view(session: &Session, cancelled: impl Future<Output = ()>) -> Report {
    show(session, cancelled, None).await
}

#[cfg(target_os = "linux")]
async fn show(
    session: &Session,
    cancelled: impl Future<Output = ()>,
    incoming: Option<incoming::Policy>,
) -> Report {
    let available = status(session);
    if available != Availability::Ready {
        return Outcome::Capability(available).into();
    }
    tokio::pin!(cancelled);
    let (mut child, player) = tokio::select! {
        biased;
        _ = &mut cancelled => return Outcome::ChannelClosed.into(),
        ready = player::Player::prepare() => match ready {
            Ok(prepared) => prepared,
            Err(e) => return e.into(),
        },
    };
    let displayed = player.displayed();
    let stop = async move {
        tokio::select! {
            biased;
            _ = &mut cancelled => Outcome::ChannelClosed,
            result = child.wait() => {
                if result.is_ok_and(|s| s.success()) && displayed.load(std::sync::atomic::Ordering::Acquire) {
                    Outcome::Displayed
                } else {
                    Outcome::PlayerFailed
                }
            }
            _ = tokio::time::sleep(Duration::from_secs(1800)) => Outcome::ChannelClosed,
        }
    };
    if let Some(policy) = incoming {
        incoming::run(session, stop, Mode::View(player), policy, None).await
    } else {
        run(session, stop, Mode::View(player)).await
    }
}

#[derive(Default)]
struct DesktopGate(tokio::sync::Mutex<()>);

async fn close_screen(channel: Option<&crate::session::Channel>, required: bool) -> ScreenClose {
    if !required {
        return ScreenClose::NotRequired;
    }
    let Some(channel) = channel.filter(|ch| !ch.is_closed()) else {
        return ScreenClose::ChannelClosed;
    };
    match timeout(
        Duration::from_secs(1),
        channel.send(&desktop::close(epoch_ms())),
    )
    .await
    {
        Ok(Ok(())) => ScreenClose::Sent,
        Ok(Err(_)) => ScreenClose::Failed,
        Err(_) => ScreenClose::TimedOut,
    }
}

async fn run(session: &Session, cancelled: impl Future<Output = Outcome>, mode: Mode) -> Report {
    let gate = session.extension::<DesktopGate>();
    let Ok(_owner) = gate.0.try_lock() else {
        return Outcome::Busy.into();
    };
    let available = status(session);
    if available != Availability::Ready {
        return Outcome::Capability(available).into();
    }
    let local = session.local_ip();
    let peer = session.peer_ip();
    if !same_lan(local, peer) {
        return Outcome::MediaUnreachable.into();
    }
    let mut updates = session.desktop_availability();
    if *updates.borrow_and_update() != Availability::Ready {
        return Outcome::ChannelClosed.into();
    }
    let mut events = session.events();
    let mut stop = Box::pin(async move {
        tokio::select! {
            biased;
            result = cancelled => result,
            _ = updates.changed() => Outcome::ChannelClosed,
            _ = async {
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tokio::select! {
                        _ = tick.tick() => {
                            if status(session) != Availability::Ready
                                || session.local_ip() != local || session.peer_ip() != peer
                                || !same_lan(local, peer) {
                                break;
                            }
                        }
                        event = events.recv() => match event {
                            Ok(SessionEvent::Disconnected(_) | SessionEvent::State(_) | SessionEvent::LinkUpgrade { .. }) | Err(_) => break,
                            _ => {}
                        },
                    }
                }
            } => Outcome::ChannelClosed,
        }
    });
    let channel = tokio::select! {
        biased;
        result = &mut stop => return result.into(),
        result = timeout(Duration::from_secs(12), session.open_cast()) => match result {
            Ok(Ok(c)) => c,
            _ => return Outcome::ChannelFailed.into(),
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
            result = &mut stop => result,
            result = async {
                requested = true;
                if !matches!(timeout(Duration::from_secs(2), channel.send(&desktop::open(epoch_ms()))).await, Ok(Ok(()))) {
                    return Outcome::ChannelFailed;
                }
                negotiate(
                    &mut incoming,
                    |p, params| media(local, peer, p, params, mode),
                    || channel.try_send(&desktop::size_receipt()),
                    &mut control,
                ).await
            } => result,
        }
    };
    // The stop future owns the child. End rendering before any network cleanup.
    drop(stop);
    drop(incoming);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let close = close_screen(Some(&channel), requested).await;
    let cleanup = async {
        channel.close().await?;
        session.retire_idle_cast(&channel).await
    };
    let retirement = match tokio::time::timeout_at(deadline, cleanup).await {
        Ok(Ok(())) => Retirement::Confirmed,
        Ok(Err(_)) => Retirement::ReleaseFailed,
        Err(_) => Retirement::ReleaseTimeout,
    };
    Report {
        controls: control.trace,
        close,
        retirement,
        ..Report::from(result)
    }
}
