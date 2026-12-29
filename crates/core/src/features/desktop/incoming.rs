//! Phone-initiated screens never send a local OPEN or claim an old SDK channel.
use super::{
    Availability, Control, DesktopGate, Mode, Outcome, desktop, epoch_ms, media, negotiate,
    same_lan, show, status,
};
use crate::{
    LinkKind, Session,
    protocol::service::CAST,
    session::{
        Channel, SessionEvent,
        incoming_cast::{Listener, Notice},
    },
};
use std::time::Duration;
use tokio::time::timeout;

pub async fn receive(
    session: &Session,
    cancelled: impl Future<Output = ()>,
    display: bool,
) -> Outcome {
    if display {
        return show(session, cancelled, true).await;
    }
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

async fn wait_channel(listener: &mut Listener) -> Result<Channel, Outcome> {
    match timeout(Duration::from_secs(60), listener.next()).await {
        Err(_) => return Err(Outcome::NoIncoming),
        Ok(Some(Notice::Failed(e))) => return Err(e),
        Ok(Some(Notice::Accepted)) => {}
        _ => return Err(Outcome::ChannelClosed),
    }
    match timeout(Duration::from_secs(15), listener.next()).await {
        Ok(Some(Notice::Ready(channel))) => Ok(channel),
        Ok(Some(Notice::Failed(e))) => Err(e),
        Ok(None) => Err(Outcome::ChannelClosed),
        _ => Err(Outcome::AssociationFailed),
    }
}

pub(super) async fn run(
    session: &Session,
    cancelled: impl Future<Output = Outcome>,
    mode: Mode,
) -> Outcome {
    let gate = session.extension::<DesktopGate>();
    let Ok(_owner) = gate.0.try_lock() else {
        return Outcome::Busy;
    };
    let mut updates = session.desktop_availability();
    let mut events = session.events();
    let available = status(session);
    if available != Availability::Ready {
        return Outcome::Capability(available);
    }
    let local = session.local_ip();
    let peer = session.peer_ip();
    let valid = move || {
        status(session) == Availability::Ready
            && session.local_ip() == local
            && session.peer_ip() == peer
            && same_lan(local, peer)
    };
    if !valid() {
        return Outcome::MediaUnreachable;
    }
    let mut stop = Box::pin(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tokio::pin!(cancelled);
        loop {
            tokio::select! {
                biased;
                result = &mut cancelled => return result,
                _ = updates.changed() => break,
                _ = tick.tick() => if !valid() { break; },
                event = events.recv() => match event {
                    Ok(SessionEvent::Disconnected(_) | SessionEvent::State(_)) | Err(_) => break,
                    _ => {}
                },
            }
        }
        Outcome::ChannelClosed
    });
    let mut listener = tokio::select! {
        biased;
        result = &mut stop => return result,
        armed = Listener::arm(session) => match armed {
            Ok(listener) => listener,
            Err(e) => return e,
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
            let channel = match wait_channel(&mut listener).await {
                Ok(channel) => channel,
                Err(e) => return e,
            };
            if channel.is_closed() || channel.service() != CAST || channel.link_kind() != LinkKind::Lan
                || channel.local_ip() != local || channel.peer_ip() != peer || !valid() {
                return Outcome::ChannelClosed;
            }
            let channel = &*active.insert(channel);
            let mut incoming = channel.subscribe();
            negotiate(&mut incoming, |port, params| media(local, peer, port, params, mode),
                || channel.try_send(&desktop::size_receipt()), &mut control).await
        } => result,
    };
    drop(stop);
    let sent = if control.created
        && let Some(channel) = &active
        && !channel.is_closed()
    {
        matches!(
            timeout(
                Duration::from_secs(1),
                channel.send(&desktop::close(epoch_ms()))
            )
            .await,
            Ok(Ok(()))
        )
    } else {
        true
    };
    if !listener.finish(session).await || !sent {
        return Outcome::CleanupUnconfirmed;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        protocol::messages::mirror::{desktop::MediaParameters, frame},
        session::ChannelEvent,
    };
    use tokio::sync::broadcast;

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
                    Outcome::WfdOptions { media_parameters }
                },
                || panic!("no reply before a resize"),
                &mut control,
            )
            .await;
            assert_eq!(result, expected);
        }
    }
}
