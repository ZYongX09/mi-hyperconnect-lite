use super::*;
use crate::protocol::messages::{device::device_service, mirror::frame};
use std::sync::atomic::{AtomicBool, Ordering};

fn phone(state: u8, features: u8) -> NetworkDevice {
    NetworkDevice {
        device_type: Some(1),
        full_id: Some(vec![b'A'; 64]),
        account_id: Some(b"account".to_vec()),
        services: vec![device_service(
            "com.xiaomi.mirror",
            "cast",
            vec![1, state, 0, features],
        )],
        ..Default::default()
    }
}

#[test]
fn only_matching_current_phone_with_complete_capabilities_is_eligible() {
    let ready = phone(0x4c, 0x80);
    let check = |dev: &NetworkDevice| availability(dev, 1, "AAAAAAAA", "account");
    assert_eq!(check(&ready), Availability::Ready);
    assert_eq!(check(&phone(0x0c, 0x80)), Availability::SwitchOff);
    for state in [0x40, 0x44, 0x48] {
        assert_eq!(check(&phone(state, 0x80)), Availability::Unsupported);
    }
    assert_eq!(check(&phone(0x4c, 0)), Availability::Unsupported);
    assert_eq!(
        availability(&ready, 2, "AAAAAAAA", "account"),
        Availability::Unavailable
    );
    assert_eq!(
        availability(&ready, 1, "AAAAAAAA", "other"),
        Availability::Unavailable
    );
    assert_eq!(
        availability(&ready, 1, "BBBBBBBB", "account"),
        Availability::Unavailable
    );
    let mut anonymous = ready.clone();
    anonymous.account_id = None;
    assert_eq!(
        availability(&anonymous, 1, "AAAAAAAA", ""),
        Availability::Unavailable
    );
    let mut dev = ready.clone();
    dev.services[0].data = Some(vec![1, 0x4c, 0]);
    assert_eq!(check(&dev), Availability::Unsupported);
    dev.services.push(ready.services[0].clone());
    assert_eq!(check(&dev), Availability::Unavailable);
    dev.services.clear();
    assert_eq!(check(&dev), Availability::Unavailable);
    let mut inactive = ready;
    inactive.services[0].status = Some(0);
    assert_eq!(check(&inactive), Availability::Unavailable);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn inspection_requires_a_valid_route_even_for_passive_greetings() {
    for parameters in [
        MediaParameters::NonEmpty,
        MediaParameters::Empty,
        MediaParameters::Absent,
    ] {
        assert_eq!(
            media(
                Ipv4Addr::LOCALHOST,
                Ipv4Addr::LOCALHOST,
                0,
                parameters,
                Mode::Inspect
            )
            .await,
            Outcome::MediaUnreachable
        );
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn opaque_inspection_reads_only_one_greeting_and_sends_nothing() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let local = Ipv4Addr::LOCALHOST;
    for (header, greeting) in [
        ("", Greeting::Standard),
        (
            "authMsg: synthetic\r\n",
            Greeting::Authentication(Authentication::MiPlay),
        ),
        (
            "WWW-Authenticate: synthetic\r\n",
            Greeting::Authentication(Authentication::Rtsp),
        ),
        (
            "WWW-Authenticate: synthetic\r\nAuthMsg: synthetic\r\n",
            Greeting::Authentication(Authentication::Mixed),
        ),
        ("X-Extra: synthetic\r\n", Greeting::Extension),
    ] {
        let listener = tokio::net::TcpListener::bind((local, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let source = async {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let messages = format!(
                "OPTIONS * RTSP/1.0\r\nCSeq: 7\r\nRequire: org.wfa.wfd1.0\r\n{header}\r\nGET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0\r\nCSeq: 8\r\n\r\n"
            );
            tcp.write_all(messages.as_bytes()).await.unwrap();
            let mut response = Vec::new();
            tcp.read_to_end(&mut response).await.unwrap();
            assert!(response.is_empty());
        };
        let check = connect_media(local, local, port, MediaParameters::NonEmpty, Mode::Inspect);
        let (outcome, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(check, source)
        })
        .await
        .unwrap();
        assert_eq!(
            outcome,
            Outcome::WfdOptions {
                media_parameters: MediaParameters::NonEmpty,
                greeting
            }
        );
    }
}

#[tokio::test]
async fn a_missing_channel_only_needs_a_close_warning_if_a_screen_was_requested() {
    assert_eq!(close_screen(None, false).await, ScreenClose::NotRequired);
    assert_eq!(close_screen(None, true).await, ScreenClose::ChannelClosed);
}

#[test]
fn deadline_distinguishes_silence_from_handshakes_and_other_control() {
    let mut control = Control::default();
    assert_eq!(control.timed_out(false), Outcome::NoResponse);
    for _ in 0..2 {
        assert_eq!(control.apply(Event::Handshake), Step::Wait);
        assert_eq!(control.timed_out(false), Outcome::HandshakeOnly);
    }
    assert_eq!(control.apply(Event::Other), Step::Wait);
    assert_eq!(control.timed_out(false), Outcome::ControlOnly);
    assert_eq!(control.apply(Event::Prepare), Step::Wait);
    assert_eq!(control.timed_out(false), Outcome::PrepareOnly);
    assert_eq!(control.timed_out(true), Outcome::InvalidResponse);
    assert_eq!(control.apply(Event::Permission(1)), Step::Wait);
    assert_eq!(control.timed_out(false), Outcome::WaitingPermission);
    assert!(!control.created);
}

#[test]
fn permission_is_never_inferred_from_a_status_or_handshake() {
    for state in [0, 1, 2, 3, 4, 5, 1000, u32::MAX] {
        let mut control = Control::default();
        assert_eq!(control.apply(Event::Handshake), Step::Wait);
        assert_eq!(control.apply(Event::SizeChanged), Step::Wait);
        let result = control.apply(Event::Permission(state));
        if matches!(state, 4 | 5) {
            assert_eq!(result, Step::End(Outcome::PermissionDenied));
        }
        assert!(!matches!(result, Step::CheckPort(..)));
        assert!(!control.created);
    }
}

#[test]
fn screen_is_bound_once_and_privacy_stops_it() {
    for (event, result) in [
        (Event::Locked, Outcome::Locked),
        (Event::Private, Outcome::Private),
        (Event::Hidden, Outcome::Hidden),
        (Event::Permission(4), Outcome::PermissionDenied),
        (Event::Disconnected, Outcome::ChannelClosed),
    ] {
        let mut control = Control::default();
        let screen = Event::Created {
            port: 11011,
            width: 1440,
            height: 3200,
            media_parameters: MediaParameters::NonEmpty,
        };
        assert_eq!(
            control.apply(screen),
            Step::CheckPort(11011, MediaParameters::NonEmpty)
        );
        assert_eq!(control.apply(Event::SizeChanged), Step::SizeReceipt);
        assert_eq!(control.apply(event), Step::End(result));
    }
}

#[tokio::test]
async fn passive_controls_never_open_or_reply_and_only_precreation_categories_are_kept() {
    use crate::protocol::messages::mirror::desktop::ControlKind as Kind;
    let (tx, mut rx) = broadcast::channel(12);
    let mut bytes = frame(16, b"synthetic-phone-info");
    bytes.extend(frame(18, &[16, 16, 32, 1]));
    bytes.extend(frame(15, &[8, 12]));
    bytes.extend(frame(15, &[8, 12]));
    bytes.extend(frame(5, &[32, 1]));
    bytes.extend(frame(56, &[24, 2]));
    bytes.extend(frame(5, &[40, 0xc4, 0x38, 48, 1, 56, 2]));
    bytes.extend(frame(15, &[8, 4]));
    for chunk in bytes.chunks(11) {
        tx.send(ChannelEvent::Data(chunk.to_vec())).unwrap();
    }
    let mut control = Control {
        incoming: true,
        ..Control::default()
    };
    let result = negotiate(
        &mut rx,
        |_, _| async { panic!("the following protection notice must win") },
        || panic!("no size receipt expected"),
        &mut control,
    )
    .await;
    assert_eq!(result, Outcome::Private);
    assert_eq!(control.trace.first, Some(Kind::PhoneInfo));
    assert_eq!(control.trace.relay, Some(RelayStatus::NoSession));
    assert_eq!(control.trace.kinds().count(), 6);
    for kind in [
        Kind::PhoneInfo,
        Kind::HandoffPrepare,
        Kind::P2pState,
        Kind::Receipt,
        Kind::Permission,
        Kind::MainScreen,
    ] {
        assert!(control.trace.contains(kind));
    }
    assert!(!control.trace.contains(Kind::Protection));
    let serialized = serde_json::to_string(&control.trace).unwrap();
    assert!(!serialized.contains("synthetic"));
}

#[tokio::test]
async fn type_two_and_capabilities_stay_passive_and_hide_their_contents() {
    use crate::protocol::messages::mirror::desktop::ControlKind as Kind;
    let (tx, mut rx) = broadcast::channel(8);
    let mut bytes = frame(18, &[8, 99, 16, 16, 32, 2]);
    bytes.extend(frame(
        18,
        &[16, 14, 26, 6, b'h', b'i', b'd', b'd', b'e', b'n'],
    ));
    bytes.extend(frame(
        64,
        b"\x0a\x22\x0a\x11com.xiaomi.mirror\x12\x0dapp_drag_drop",
    ));
    bytes.extend(frame(18, &[16, 10]));
    for chunk in bytes.chunks(16) {
        tx.send(ChannelEvent::Data(chunk.to_vec())).unwrap();
    }
    drop(tx);
    let mut control = Control {
        incoming: true,
        ..Default::default()
    };
    let outcome = negotiate(
        &mut rx,
        |_, _| async { panic!() },
        || panic!(),
        &mut control,
    )
    .await;
    assert_eq!(outcome, Outcome::ChannelClosed);
    assert_eq!(control.trace.first, Some(Kind::HandoffPrepare));
    assert_eq!(control.trace.relay, Some(RelayStatus::Two));
    assert_eq!(control.trace.kinds().count(), 4);
    for kind in [Kind::MccTips, Kind::QueryHotspot, Kind::DragCapability] {
        assert!(control.trace.contains(kind));
    }
    assert!(!control.needs_close());
    let serialized = serde_json::to_string(&control.trace).unwrap();
    for marker in ["hidden", "com.xiaomi.mirror", "app_drag_drop"] {
        assert!(!serialized.contains(marker));
    }
}

#[tokio::test]
async fn app_relay_waits_for_device_sync_and_local_ack_before_requesting_once() {
    use tokio::sync::{mpsc, oneshot, watch};
    let (tx, mut rx) = broadcast::channel(8);
    let (sync, updates) = watch::channel((DeviceSync::Accepted, SyncDetails::default()));
    let (write, mut sent) = mpsc::unbounded_channel();
    let send = |data: &[u8]| {
        let (ack, result) = oneshot::channel();
        write.send((data.to_vec(), ack)).unwrap();
        Ok(result)
    };
    let mut control = Control {
        incoming: true,
        ..Default::default()
    };
    let target = relay::Target {
        request: relay::Request::App,
        updates,
        send: &send,
    };
    let prepare = frame(18, &[8, 42, 16, 16, 32, 1]);
    for chunk in prepare.chunks(4) {
        tx.send(ChannelEvent::Data(chunk.to_vec())).unwrap();
    }
    let run = negotiate_with_relay(
        &mut rx,
        |_, _| async { panic!("no screen created") },
        || panic!("no size reply"),
        &mut control,
        Some(target),
    );
    let phone = async {
        tokio::task::yield_now().await;
        assert!(sent.try_recv().is_err());
        sync.send((
            DeviceSync::Replied,
            SyncDetails {
                attempts: 1,
                frame: Some(SyncFrame::Sdk),
                ..Default::default()
            },
        ))
        .unwrap();
        let (reply, ack) = sent.recv().await.unwrap();
        assert_eq!(reply, frame(18, &[8, 42, 16, 17, 32, 1]));
        tx.send(ChannelEvent::Data(frame(64, &[]))).unwrap();
        tokio::task::yield_now().await;
        assert!(sent.try_recv().is_err());
        ack.send(Ok(())).unwrap();
        let (open, _) = sent.recv().await.unwrap();
        assert_eq!(open, frame(12, &[24, 4, 56, 6]));
        tx.send(ChannelEvent::Data(prepare)).unwrap();
    };
    let (outcome, ()) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, phone) })
            .await
            .unwrap();
    assert_eq!(outcome, Outcome::RelayEnded);
    assert!(sent.try_recv().is_err());
    assert_eq!(control.trace.relay, Some(RelayStatus::OpenQueued));
    assert!(control.needs_close());
    assert!(!control.created);
}

#[tokio::test]
async fn failed_ack_new_sync_or_revocation_cannot_open_a_relay() {
    use tokio::sync::{mpsc, oneshot, watch};
    for expected in [
        Outcome::RelayFailed,
        Outcome::RelayEnded,
        Outcome::Locked,
        Outcome::PermissionDenied,
    ] {
        let (tx, mut rx) = broadcast::channel(8);
        let details = SyncDetails {
            attempts: 1,
            frame: Some(SyncFrame::Networking),
            ..Default::default()
        };
        let (sync, updates) = watch::channel((DeviceSync::Replied, details));
        let (write, mut sent) = mpsc::unbounded_channel();
        let send = |data: &[u8]| {
            assert_eq!(data, frame(18, &[8, 42, 16, 17, 32, 1]));
            let (ack, result) = oneshot::channel();
            write.send(ack).unwrap();
            Ok(result)
        };
        tx.send(ChannelEvent::Data(frame(18, &[8, 42, 16, 16, 32, 1])))
            .unwrap();
        let mut control = Control {
            incoming: true,
            ..Default::default()
        };
        let target = relay::Target {
            request: relay::Request::App,
            updates,
            send: &send,
        };
        let run = negotiate_with_relay(
            &mut rx,
            |_, _| async { panic!() },
            || panic!(),
            &mut control,
            Some(target),
        );
        let phone = async {
            let ack = sent.recv().await.unwrap();
            match expected {
                Outcome::RelayFailed => {
                    ack.send(Err(anyhow::anyhow!("local failure"))).unwrap();
                }
                Outcome::RelayEnded => {
                    sync.send((
                        DeviceSync::Confirmed,
                        SyncDetails {
                            attempts: 2,
                            ..details
                        },
                    ))
                    .unwrap();
                    ack.send(Ok(())).unwrap();
                }
                Outcome::Locked => {
                    tx.send(ChannelEvent::Data(frame(15, &[8, 2]))).unwrap();
                    ack.send(Ok(())).unwrap();
                }
                _ => {
                    tx.send(ChannelEvent::Data(frame(56, &[24, 4]))).unwrap();
                    ack.send(Ok(())).unwrap();
                }
            }
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, phone) })
                .await
                .unwrap();
        assert_eq!(result, expected);
        assert_eq!(control.trace.relay, Some(RelayStatus::AckQueued));
        assert!(!control.needs_close());
        assert!(sent.try_recv().is_err());
    }
}

#[test]
fn only_a_fresh_explicit_app_prepare_can_arm_a_response() {
    use crate::protocol::messages::mirror::desktop::ControlKind;
    use tokio::sync::watch;
    for (payload, expected) in [
        (&[8, 42, 16, 16, 32, 1][..], RelayStatus::WaitSync),
        (&[8, 42, 16, 16, 32, 0], RelayStatus::Zero),
        (&[16, 16, 32, 0], RelayStatus::ZeroNoId),
        (&[8, 42, 16, 16, 32, 2], RelayStatus::Two),
        (&[16, 16, 32, 2], RelayStatus::TwoNoId),
        (&[8, 42, 16, 16, 32, 6], RelayStatus::OtherType),
        (&[8, 42, 16, 16], RelayStatus::MissingType),
        (&[16, 16, 32, 1], RelayStatus::NoSession),
        (&[8, 42, 16, 16, 32, 1, 32, 1], RelayStatus::Invalid),
    ] {
        for active in [false, true] {
            let (_tx, updates) = watch::channel((DeviceSync::NotSeen, SyncDetails::default()));
            let target = active.then_some(relay::Target {
                request: relay::Request::App,
                updates,
                send: &|_| panic!(),
            });
            let mut responder = relay::Responder::new(target);
            let mut control = Control {
                incoming: true,
                ..Default::default()
            };
            control.trace.observe(ControlKind::HandoffPrepare);
            responder
                .observe(&mut control, ControlKind::HandoffPrepare, payload)
                .unwrap();
            assert_eq!(
                responder.pending(),
                active && expected == RelayStatus::WaitSync
            );
            let status = if !active && expected == RelayStatus::WaitSync {
                RelayStatus::App
            } else {
                expected
            };
            assert_eq!(control.trace.relay, Some(status));
            assert!(!control.needs_close());
        }
    }
}

#[tokio::test]
async fn local_main_request_waits_for_verified_sync_and_sends_only_an_ordinary_open() {
    use tokio::sync::{mpsc, oneshot, watch};
    let (tx, mut rx) = broadcast::channel(8);
    let (sync, updates) = watch::channel((DeviceSync::Accepted, SyncDetails::default()));
    let (write, mut sent) = mpsc::unbounded_channel();
    let send = |data: &[u8]| {
        write.send(data.to_vec()).unwrap();
        Ok(oneshot::channel().1)
    };
    let target = relay::Target {
        request: relay::Request::Main,
        updates,
        send: &send,
    };
    let mut control = Control {
        incoming: true,
        ..Default::default()
    };
    let prepare = frame(18, &[8, 42, 16, 16, 32, 0]);
    for part in prepare.chunks(4) {
        tx.send(ChannelEvent::Data(part.to_vec())).unwrap();
    }
    let run = negotiate_with_relay(
        &mut rx,
        |_, _| async { panic!() },
        || panic!(),
        &mut control,
        Some(target),
    );
    let phone = async {
        tokio::task::yield_now().await;
        assert!(sent.try_recv().is_err());
        sync.send((
            DeviceSync::Replied,
            SyncDetails {
                attempts: 1,
                frame: Some(SyncFrame::Sdk),
                modules: Some(SyncModules::MessageCenter),
                ..Default::default()
            },
        ))
        .unwrap();
        let open = sent.recv().await.unwrap();
        assert_eq!(open[0], 12);
        assert_eq!(open[5], 8);
        let mut bytes = &open[6..];
        let clock = prost::encoding::decode_varint(&mut bytes).unwrap();
        assert!(clock > 42);
        assert_eq!(open, desktop::open(clock));
        tx.send(ChannelEvent::Data(prepare)).unwrap();
    };
    let (outcome, ()) =
        tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(run, phone) })
            .await
            .unwrap();
    assert_eq!(outcome, Outcome::RelayEnded);
    assert!(sent.try_recv().is_err());
    assert_eq!(control.trace.relay, Some(RelayStatus::MainQueued));
    assert!(control.needs_close());
    assert!(!control.created);
}

#[tokio::test]
async fn main_request_does_not_fall_back_to_app_ack_or_open_on_ambiguous_input() {
    use tokio::sync::watch;
    let zero = frame(18, &[8, 42, 16, 16, 32, 0]);
    let lock = frame(15, &[8, 2]);
    for packets in [
        vec![frame(18, &[8, 42, 16, 16, 32, 1])],
        vec![frame(18, &[8, 42, 16, 16, 32, 2])],
        vec![frame(18, &[8, 42, 16, 16, 32, 7])],
        vec![frame(18, &[8, 42, 16, 16])],
        vec![frame(18, &[16, 16, 32, 0])],
        vec![frame(18, &[8, 42, 16, 16, 32, 0, 32, 1])],
        vec![frame(64, &[]), zero.clone()],
        vec![zero.clone(), zero.clone()],
        vec![zero.clone(), frame(56, &[24, 1])],
        vec![zero.clone(), frame(56, &[24, 4])],
        vec![zero.clone(), frame(15, &[8, 4])],
        vec![zero.clone(), frame(18, &[16, 8])],
        vec![zero.clone(), frame(18, &[16, 8, 16, 14])],
        vec![zero.clone(), frame(18, &[16, 11])],
        vec![zero.clone(), frame(22, &[])],
        vec![
            [zero.clone(), lock[..6].to_vec()].concat(),
            lock[6..].to_vec(),
        ],
    ] {
        let (tx, mut rx) = broadcast::channel(8);
        let (_sync, updates) = watch::channel((
            DeviceSync::Confirmed,
            SyncDetails {
                attempts: 1,
                frame: Some(SyncFrame::Sdk),
                ..Default::default()
            },
        ));
        let mut control = Control {
            incoming: true,
            ..Default::default()
        };
        let target = relay::Target {
            request: relay::Request::Main,
            updates,
            send: &|_| panic!("unauthorized frame"),
        };
        for packet in packets {
            tx.send(ChannelEvent::Data(packet)).unwrap();
        }
        let run = negotiate_with_relay(
            &mut rx,
            |_, _| async { panic!() },
            || panic!(),
            &mut control,
            Some(target),
        );
        let disconnect = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            drop(tx);
        };
        let (_outcome, ()) = tokio::join!(run, disconnect);
        assert!(!control.needs_close());
    }
}

#[tokio::test]
async fn queued_or_fragmented_revocation_and_invalid_prepares_block_relay() {
    use tokio::sync::watch;
    let prepare = frame(18, &[8, 42, 16, 16, 32, 1]);
    let locked = frame(15, &[8, 6]);
    for (packets, expected) in [
        (
            vec![[prepare.clone(), frame(56, &[24, 4])].concat()],
            Outcome::PermissionDenied,
        ),
        (vec![prepare.clone(), frame(15, &[8, 4])], Outcome::Private),
        (
            vec![
                [prepare.clone(), locked[..6].to_vec()].concat(),
                locked[6..].to_vec(),
            ],
            Outcome::Locked,
        ),
        (
            vec![prepare.clone(), frame(18, &[16, 8])],
            Outcome::AppLocked,
        ),
        (
            vec![prepare.clone(), frame(18, &[16, 11])],
            Outcome::RelayEnded,
        ),
        (vec![prepare.clone(), prepare.clone()], Outcome::RelayEnded),
    ] {
        let (tx, mut rx) = broadcast::channel(8);
        let (_sync, updates) = watch::channel((
            DeviceSync::Confirmed,
            SyncDetails {
                attempts: 1,
                frame: Some(SyncFrame::Networking),
                ..Default::default()
            },
        ));
        let target = relay::Target {
            request: relay::Request::App,
            updates,
            send: &|_| panic!("revocation must win"),
        };
        for packet in packets {
            tx.send(ChannelEvent::Data(packet)).unwrap();
        }
        let mut control = Control {
            incoming: true,
            ..Default::default()
        };
        let result = negotiate_with_relay(
            &mut rx,
            |_, _| async { panic!() },
            || panic!(),
            &mut control,
            Some(target),
        )
        .await;
        assert_eq!(result, expected);
        assert!(!control.needs_close());
    }
}

#[tokio::test]
async fn same_packet_revocation_wins_before_opening_any_socket() {
    let create = frame(5, &[40, 0xc4, 0x38, 48, 1, 56, 2]);
    for (ending, expected) in [
        (frame(56, &[24, 4]), Outcome::PermissionDenied),
        (frame(56, &[24, 1]), Outcome::WaitingPermission),
        (
            frame(5, &[24, 1, 0xd2, 1, 0]),
            Outcome::ParametersChanged(MediaParameters::Empty),
        ),
        (frame(15, &[8, 6, 48, 1]), Outcome::Locked),
        (frame(15, &[8, 4, 48, 1]), Outcome::Private),
        (frame(5, &[24, 3]), Outcome::Hidden),
        (create.clone(), Outcome::InvalidResponse),
        (vec![0; 256 * 5], Outcome::InvalidResponse),
    ] {
        let (tx, mut rx) = broadcast::channel(8);
        let attempted = AtomicBool::new(false);
        tx.send(ChannelEvent::Data([create.clone(), ending].concat()))
            .unwrap();
        let result = negotiate(
            &mut rx,
            |_, _| async {
                attempted.store(true, Ordering::Release);
                Outcome::NotWfd
            },
            || Ok(()),
            &mut Control::default(),
        )
        .await;
        assert_eq!(result, expected);
        assert!(!attempted.load(Ordering::Acquire));
    }
}

#[tokio::test]
async fn revocation_drops_a_live_media_future_before_returning() {
    for (message, outcome) in [
        (frame(15, &[8, 2, 48, 1]), Outcome::Locked),
        (frame(15, &[8, 4, 48, 1]), Outcome::Private),
        (frame(56, &[24, 5]), Outcome::PermissionDenied),
        (
            frame(5, &[24, 1, 0xd2, 1, 0]),
            Outcome::ParametersChanged(MediaParameters::Empty),
        ),
    ] {
        let (tx, mut rx) = broadcast::channel(8);
        tx.send(ChannelEvent::Data(frame(
            5,
            &[40, 0xc4, 0x38, 48, 1, 56, 2],
        )))
        .unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (open, closed) = tokio::sync::oneshot::channel::<()>();
        let mut control = Control::default();
        let view = negotiate(
            &mut rx,
            |_, _| async move {
                let _lease = open;
                started.send(()).unwrap();
                std::future::pending().await
            },
            || Ok(()),
            &mut control,
        );
        let revoke = async {
            ready.await.unwrap();
            tx.send(ChannelEvent::Data(message)).unwrap();
            assert!(closed.await.is_err());
        };
        let (result, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(view, revoke) })
                .await
                .unwrap();
        assert_eq!(result, outcome);
    }
}

#[tokio::test]
async fn a_split_privacy_notice_blocks_media_until_decoded() {
    let (tx, mut rx) = broadcast::channel(8);
    let mut create = frame(5, &[40, 0xc4, 0x38, 48, 1, 56, 2]);
    let private = frame(15, &[8, 4, 48, 1]);
    create.extend_from_slice(&private[..6]);
    tx.send(ChannelEvent::Data(create)).unwrap();
    let mut control = Control::default();
    let pending = negotiate(
        &mut rx,
        |_, _| async { panic!("partial privacy notice must pause media") },
        || Ok(()),
        &mut control,
    );
    tokio::pin!(pending);
    tokio::select! {
        biased;
        _ = &mut pending => panic!("did not wait for the rest of the frame"),
        _ = tokio::task::yield_now() => {}
    }
    tx.send(ChannelEvent::Data(private[6..].to_vec())).unwrap();
    assert_eq!(pending.await, Outcome::Private);
}

#[tokio::test]
async fn pending_permission_cannot_be_overridden_by_a_create_or_status() {
    for state in [vec![24, 1], vec![24, 0xe8, 7]] {
        let (tx, mut rx) = broadcast::channel(8);
        let mut bytes = frame(56, &state);
        bytes.extend(frame(56, &[24, 3]));
        bytes.extend(frame(5, &[40, 0xc4, 0x38, 48, 1, 56, 2]));
        tx.send(ChannelEvent::Data(bytes)).unwrap();
        let result = negotiate(
            &mut rx,
            |_, _| async { panic!("must not connect while permission is pending") },
            || Ok(()),
            &mut Control::default(),
        )
        .await;
        assert_eq!(result, Outcome::WaitingPermission);
    }
}

#[tokio::test]
async fn empty_create_and_nonempty_update_cannot_start_media_together() {
    let (tx, mut rx) = broadcast::channel(8);
    let create = frame(5, &[40, 0xc4, 0x38, 48, 1, 56, 2, 0xd2, 1, 0]);
    let update = frame(5, &[24, 1, 0xd2, 1, 1, 0]);
    tx.send(ChannelEvent::Data([create, update].concat()))
        .unwrap();
    let result = negotiate(
        &mut rx,
        |_, shape| {
            assert_eq!(shape, MediaParameters::Empty);
            async { panic!("updated requirements must be processed before opening media") }
        },
        || Ok(()),
        &mut Control::default(),
    )
    .await;
    assert_eq!(
        result,
        Outcome::ParametersChanged(MediaParameters::NonEmpty)
    );
}

#[tokio::test]
async fn fragmented_create_uses_the_returned_port_and_not_a_default() {
    let (tx, mut rx) = broadcast::channel(8);
    let mut bytes = frame(1, &[48, 1]);
    bytes.extend(frame(5, &[16, 1, 40, 80]));
    bytes.extend(frame(5, &[40, 0x81, 0x40, 48, 1, 56, 2]));
    bytes.extend(frame(5, &[24, 1]));
    for chunk in bytes.chunks(6) {
        tx.send(ChannelEvent::Data(chunk.to_vec())).unwrap();
    }
    let ack = AtomicBool::new(false);
    let result = negotiate(
        &mut rx,
        |port, params| async move {
            assert_eq!(port, 8193);
            Outcome::WfdOptions {
                media_parameters: params,
                greeting: Greeting::Standard,
            }
        },
        || {
            ack.store(true, Ordering::Release);
            Ok(())
        },
        &mut Control::default(),
    )
    .await;
    assert!(ack.load(Ordering::Acquire));
    assert_eq!(
        result,
        Outcome::WfdOptions {
            media_parameters: MediaParameters::Absent,
            greeting: Greeting::Standard,
        }
    );
}
