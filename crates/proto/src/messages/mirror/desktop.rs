//! Main-screen control on the authenticated CAST channel, not the MiPlay stream.
use super::{TYPE_SCREEN, TYPE_SCREEN_COMMAND, frame_msg, pb};
use crate::Result;
use anyhow::ensure;
use prost::Message;

const HANDSHAKE: u8 = 1;
const VALUE_CHANGED: u8 = 15;
const PERMISSION: u8 = 56;

/// Field 1 is the sender's clock in milliseconds, not a persistent screen handle.
pub fn open(now_ms: u64) -> Vec<u8> {
    frame_msg(
        TYPE_SCREEN_COMMAND,
        &pb::ScreenCommandMsg {
            session_id: Some(now_ms),
            command: Some(4),
            ..Default::default()
        },
    )
}

pub fn close(now_ms: u64) -> Vec<u8> {
    // Main screen and CLOSE_SCREEN are both zero; the native writer omits them.
    super::ScreenCommand::Close {
        session_id: now_ms,
        screen_id: 0,
    }
    .encode()
}

pub fn size_receipt() -> Vec<u8> {
    frame_msg(
        TYPE_SCREEN,
        &pb::DesktopConfiguration {
            configuration: Some(1),
            acknowledged: Some(true),
            ..Default::default()
        },
    )
}

/// Only the shape of field 26 may leave the control decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MediaParameters {
    Absent,
    Empty,
    NonEmpty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Handshake,
    Created {
        port: u16,
        width: u32,
        height: u32,
        media_parameters: MediaParameters,
    },
    SizeChanged,
    OtherScreen,
    Prepare,
    MediaParametersChanged(MediaParameters),
    Hidden,
    Permission(u32),
    Locked,
    Private,
    Disconnected,
    Other,
}

// Do not project opaque media parameters into a loggable protobuf. Reject
// duplicates rather than letting a trailing empty field erase a requirement.
fn classify_parameters(mut bytes: &[u8]) -> Result<MediaParameters> {
    use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, skip_field};
    let mut result = MediaParameters::Absent;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes)?;
        if tag != 26 {
            skip_field(wire, tag, &mut bytes, DecodeContext::default())?;
            continue;
        }
        ensure!(
            wire == WireType::LengthDelimited && result == MediaParameters::Absent,
            "invalid or duplicate media parameters"
        );
        let len = usize::try_from(decode_varint(&mut bytes)?)?;
        ensure!(len <= bytes.len(), "truncated media parameters");
        result = if len == 0 {
            MediaParameters::Empty
        } else {
            MediaParameters::NonEmpty
        };
        bytes = &bytes[len..];
    }
    Ok(result)
}

/// An app relay must echo the initiating session, never a local clock or a previous request.
pub struct AppRelay(std::num::NonZeroU64);

impl AppRelay {
    pub fn acknowledgement(&self) -> Vec<u8> {
        super::simple_event(self.0.get(), 17, 1)
    }
}

pub enum RelayPrepare {
    App(AppRelay),
    // These are wire shapes, not assertions about the user's intent.
    Zero { has_session: bool },
    Two { has_session: bool },
    MissingType,
    OtherType,
    MissingSession,
}

/// The simple event's value is a oneof. Reject duplicates and conflicting arms
/// before treating field 4 as an app relay; do not project strings or payloads.
pub fn relay_prepare(mut bytes: &[u8]) -> Result<RelayPrepare> {
    use prost::encoding::{WireType, decode_key, decode_varint};
    let (mut session, mut event, mut relay) = (None, None, None);
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes)?;
        ensure!(wire == WireType::Varint, "invalid relay value");
        let field = match tag {
            1 => &mut session,
            2 => &mut event,
            4 => &mut relay,
            _ => anyhow::bail!("unsupported relay field"),
        };
        ensure!(field.is_none(), "duplicate relay field");
        *field = Some(decode_varint(&mut bytes)?);
    }
    ensure!(event == Some(16), "not a relay prepare event");
    let session = session.and_then(std::num::NonZeroU64::new);
    Ok(match relay {
        None => RelayPrepare::MissingType,
        Some(0) => RelayPrepare::Zero {
            has_session: session.is_some(),
        },
        Some(1) => match session {
            Some(id) => RelayPrepare::App(AppRelay(id)),
            None => RelayPrepare::MissingSession,
        },
        Some(2) => RelayPrepare::Two {
            has_session: session.is_some(),
        },
        Some(_) => RelayPrepare::OtherType,
    })
}

/// Coarse observations only. These categories never select an action or grant permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u8)]
pub enum ControlKind {
    Handshake,
    MainScreen,
    OtherScreen,
    Prepare,
    Size,
    Receipt,
    SubscreenUpdate,
    ScreenUpdate,
    UnknownConfig,
    Permission,
    Protection,
    ProtectionOff,
    Disconnect,
    NetworkState,
    P2pState,
    Status,
    PhoneInfo,
    Simple,
    PhoneTimeout,
    WifiStatus,
    HandoffPrepare,
    ScreenButton,
    ScreenCommand,
    Relay,
    FunctionStatus,
    Broadcast,
    Other,
    AppLocked,
    RelayState,
    SyncReply,
    HandoffReply,
}

fn passive_kind(kind: u8, payload: &[u8]) -> ControlKind {
    use super::{
        TYPE_RELAY_APP, TYPE_RELAY_APP_INTENT, TYPE_RELAY_BROWSER, TYPE_RELAY_OFFICE,
        TYPE_SIMPLE_EVENT,
    };
    match kind {
        TYPE_SCREEN_COMMAND => ControlKind::ScreenCommand,
        16 => ControlKind::PhoneInfo,
        TYPE_SIMPLE_EVENT => match pb::DesktopSimpleEvent::decode(payload)
            .ok()
            .and_then(|msg| msg.event)
        {
            Some(8) => ControlKind::AppLocked,
            Some(11) => ControlKind::PhoneTimeout,
            Some(12) => ControlKind::RelayState,
            Some(13) => ControlKind::WifiStatus,
            Some(15) => ControlKind::SyncReply,
            Some(16) => ControlKind::HandoffPrepare,
            Some(17) => ControlKind::HandoffReply,
            Some(36) => ControlKind::ScreenButton,
            _ => ControlKind::Simple,
        },
        TYPE_RELAY_APP
        | TYPE_RELAY_APP_INTENT
        | TYPE_RELAY_BROWSER
        | TYPE_RELAY_OFFICE
        | 21
        | 27 => ControlKind::Relay,
        38 => ControlKind::Broadcast,
        64 => ControlKind::FunctionStatus,
        _ => ControlKind::Other,
    }
}

pub fn decode(kind: u8, payload: &[u8]) -> Result<Event> {
    decode_observed(kind, payload).map(|(event, _)| event)
}

pub fn decode_observed(kind: u8, payload: &[u8]) -> Result<(Event, ControlKind)> {
    use ControlKind as Kind;
    Ok(match kind {
        HANDSHAKE => {
            pb::DesktopHandshake::decode(payload)?;
            (Event::Handshake, Kind::Handshake)
        }
        TYPE_SCREEN => {
            let msg = pb::DesktopConfiguration::decode(payload)?;
            if msg.screen_id() != 0 {
                return Ok(if msg.configuration() == 0 && !msg.acknowledged() {
                    (Event::OtherScreen, Kind::OtherScreen)
                } else {
                    (Event::Other, Kind::SubscreenUpdate)
                });
            }
            let media_parameters = classify_parameters(payload)?;
            match msg.configuration() {
                3 => (Event::Hidden, Kind::ScreenUpdate),
                _ if media_parameters != MediaParameters::Absent
                    && (msg.acknowledged() || msg.configuration() != 0) =>
                {
                    (
                        Event::MediaParametersChanged(media_parameters),
                        Kind::ScreenUpdate,
                    )
                }
                _ if msg.acknowledged() => (Event::Other, Kind::Receipt),
                12 => (Event::Prepare, Kind::Prepare),
                0 if msg.create_from() != 0 => (Event::OtherScreen, Kind::OtherScreen),
                0 => {
                    let port = u16::try_from(msg.port())?;
                    ensure!(port >= 1024, "missing or reserved media port");
                    let (width, height) = (msg.width(), msg.height());
                    ensure!(
                        (1..=16384).contains(&width) && (1..=16384).contains(&height),
                        "invalid screen dimensions"
                    );
                    (
                        Event::Created {
                            port,
                            width,
                            height,
                            media_parameters,
                        },
                        Kind::MainScreen,
                    )
                }
                1 => (Event::SizeChanged, Kind::Size),
                2 | 4..=11 | 13 | 14 => (Event::Other, Kind::ScreenUpdate),
                _ => (Event::Other, Kind::UnknownConfig),
            }
        }
        PERMISSION => (
            Event::Permission(pb::ScreenPermission::decode(payload)?.state()),
            Kind::Permission,
        ),
        VALUE_CHANGED => {
            let msg = pb::DesktopValue::decode(payload)?;
            match msg.kind() {
                2 | 6 if msg.enabled != Some(false) => (Event::Locked, Kind::Protection),
                4 if msg.enabled != Some(false) => (Event::Private, Kind::Protection),
                2 | 4 | 6 => (Event::Other, Kind::ProtectionOff),
                5 => (Event::Disconnected, Kind::Disconnect),
                7 => (Event::Other, Kind::NetworkState),
                12 => (Event::Other, Kind::P2pState),
                _ => (Event::Other, Kind::Status),
            }
        }
        _ => (Event::Other, passive_kind(kind, payload)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::mirror::FrameDecoder;

    #[test]
    fn main_screen_action_and_size_receipt_are_distinct() {
        assert_eq!(open(300), [12, 5, 0, 0, 0, 8, 0xac, 2, 24, 4]);
        assert_eq!(close(301), [12, 3, 0, 0, 0, 8, 0xad, 2]);
        assert_eq!(size_receipt(), [5, 4, 0, 0, 0, 24, 1, 32, 1]);
        assert_eq!(decode(5, &size_receipt()[5..]).unwrap(), Event::Other);
    }

    #[test]
    fn app_relay_echoes_only_the_current_session_in_the_connect_response() {
        let RelayPrepare::App(app) = relay_prepare(&[8, 0xac, 2, 16, 16, 32, 1]).unwrap() else {
            panic!()
        };
        assert_eq!(
            app.acknowledgement(),
            [18, 7, 0, 0, 0, 8, 0xac, 2, 16, 17, 32, 1]
        );
        assert_eq!(
            super::super::open_mirror_from_send_app(),
            [12, 4, 0, 0, 0, 24, 4, 56, 6]
        );
        assert_eq!(
            decode_observed(18, &[16, 8]).unwrap().1,
            ControlKind::AppLocked
        );
    }

    #[test]
    fn incomplete_ambiguous_and_non_app_prepares_cannot_issue_a_reply() {
        for bytes in [&[16, 16, 32, 1][..], &[8, 0, 16, 16, 32, 1]] {
            assert!(matches!(
                relay_prepare(bytes),
                Ok(RelayPrepare::MissingSession)
            ));
        }
        assert!(matches!(
            relay_prepare(&[8, 1, 16, 16]),
            Ok(RelayPrepare::MissingType)
        ));
        for id in [0, 42] {
            assert!(matches!(
                relay_prepare(&[8, id, 16, 16, 32, 0]),
                Ok(RelayPrepare::Zero { has_session }) if has_session == (id != 0)
            ));
            assert!(matches!(
                relay_prepare(&[8, id, 16, 16, 32, 2]),
                Ok(RelayPrepare::Two { has_session }) if has_session == (id != 0)
            ));
        }
        assert!(matches!(
            relay_prepare(&[16, 16, 32, 0]),
            Ok(RelayPrepare::Zero { has_session: false })
        ));
        for kind in [3, 6, 127] {
            assert!(matches!(
                relay_prepare(&[8, 1, 16, 16, 32, kind]),
                Ok(RelayPrepare::OtherType)
            ));
        }
        let prepare = [8, 1, 16, 16, 32, 1];
        for extra in [
            &[8, 2][..],
            &[16, 16],
            &[16, 17],
            &[32, 1],
            &[26, 0],
            &[40, 2],
            &[48, 1],
            &[56, 1],
            &[32, 0x80],
        ] {
            assert!(relay_prepare(&[prepare.as_slice(), extra].concat()).is_err());
            assert!(relay_prepare(&[extra, prepare.as_slice()].concat()).is_err());
        }
        assert!(relay_prepare(&[8, 1, 16, 17, 32, 1]).is_err());
        assert!(
            relay_prepare(&[8, 1, 16, 16, 32, 0x81, 0x80, 0x80, 0x80, 0x10])
                .is_ok_and(|kind| matches!(kind, RelayPrepare::OtherType))
        );
    }

    #[test]
    fn classify_passive_events_without_acting_on_values_or_unknown_codes() {
        use ControlKind as Kind;
        for (event, category) in [
            (11, Kind::PhoneTimeout),
            (12, Kind::RelayState),
            (13, Kind::WifiStatus),
            (15, Kind::SyncReply),
            (16, Kind::HandoffPrepare),
            (17, Kind::HandoffReply),
            (36, Kind::ScreenButton),
            (99, Kind::Simple),
        ] {
            let payload = [8, 42, 16, event, 26, 3, b'a', b'b', b'c'];
            assert_eq!(
                decode_observed(18, &payload).unwrap(),
                (Event::Other, category)
            );
            assert_eq!(decode(18, &payload).unwrap(), Event::Other);
        }
        for (kind, category) in [
            (16, Kind::PhoneInfo),
            (18, Kind::Simple),
            (22, Kind::Relay),
            (38, Kind::Broadcast),
            (64, Kind::FunctionStatus),
            (255, Kind::Other),
        ] {
            assert_eq!(
                decode_observed(kind, &[0xff]).unwrap(),
                (Event::Other, category)
            );
        }
        assert_eq!(
            decode_observed(15, &[8, 7]).unwrap(),
            (Event::Other, Kind::NetworkState)
        );
        assert_eq!(
            decode_observed(15, &[8, 12]).unwrap(),
            (Event::Other, Kind::P2pState)
        );
        assert_eq!(
            decode_observed(15, &[8, 4, 48, 0]).unwrap(),
            (Event::Other, Kind::ProtectionOff)
        );
        assert_eq!(
            decode_observed(15, &[8, 4]).unwrap(),
            (Event::Private, Kind::Protection)
        );
    }

    #[test]
    fn configuration_categories_keep_screen_and_parameter_precedence() {
        use ControlKind as Kind;
        for (data, category) in [
            (&[32, 1][..], Kind::Receipt),
            (&[16, 1, 24, 1], Kind::SubscreenUpdate),
            (&[24, 4], Kind::ScreenUpdate),
            (&[24, 99], Kind::UnknownConfig),
        ] {
            assert_eq!(decode_observed(5, data).unwrap(), (Event::Other, category));
        }
        assert_eq!(
            decode_observed(5, &[32, 1, 0xd2, 1, 0]).unwrap().0,
            Event::MediaParametersChanged(MediaParameters::Empty)
        );
        assert_eq!(
            decode_observed(5, &[24, 3, 32, 1]).unwrap().0,
            Event::Hidden
        );
        assert!(decode_observed(5, &[32, 1, 0xd2, 1, 3]).is_err());
    }

    #[test]
    fn fragmented_create_uses_default_zero_discriminators() {
        let mut decoder = FrameDecoder::default();
        let mut bytes = vec![
            5, 13, 0, 0, 0, 40, 0xc4, 0x38, 48, 0xb8, 8, 56, 0xe0, 0x12, 0xd2, 1, 1, 42,
        ];
        bytes.extend_from_slice(&[56, 2, 0, 0, 0, 24, 5]);
        let mut out = Vec::new();
        for chunk in bytes.chunks(3) {
            for frame in decoder.feed(chunk).unwrap() {
                out.push(decode(frame.message_type, &frame.payload).unwrap());
            }
        }
        assert_eq!(
            out,
            [
                Event::Created {
                    port: 7236,
                    width: 1080,
                    height: 2400,
                    media_parameters: MediaParameters::NonEmpty
                },
                Event::Permission(5)
            ]
        );
    }

    #[test]
    fn subwindows_and_resize_are_never_main_screen_creation() {
        assert_eq!(decode(5, &[16, 1, 24, 0]).unwrap(), Event::OtherScreen);
        for source in [1, 6, 7, 11, 255] {
            let payload = pb::DesktopConfiguration {
                create_from: Some(source),
                ..Default::default()
            };
            assert_eq!(
                decode(5, &payload.encode_to_vec()).unwrap(),
                Event::OtherScreen
            );
        }
        assert_eq!(decode(5, &[24, 12]).unwrap(), Event::Prepare);
        assert_eq!(decode(5, &[24, 1]).unwrap(), Event::SizeChanged);
        assert_eq!(decode(5, &[24, 3]).unwrap(), Event::Hidden);
        assert!(decode(5, &[]).is_err());
        assert!(decode(5, &[40, 0x80, 0x80, 4, 48, 1, 56, 2]).is_err());
        assert!(decode(5, &[40, 80, 48, 1, 56, 2]).is_err());
        assert!(decode(5, &[40, 0xc4, 0x38, 48, 1, 56, 2, 0xd2, 1, 5]).is_err());
    }

    #[test]
    fn parameter_shape_is_checked_without_exposing_contents() {
        let screen = [40, 0xc4, 0x38, 48, 1, 56, 2];
        for (prefix, expected) in [
            (&[][..], MediaParameters::Absent),
            (&[0xd2, 1, 0], MediaParameters::Empty),
            (&[0xd2, 1, 1, 0], MediaParameters::NonEmpty),
            (&[0xd2, 1, 2, 0xff, 0xfe], MediaParameters::NonEmpty),
        ] {
            let event = decode(5, &[prefix, &screen].concat()).unwrap();
            assert!(
                matches!(event, Event::Created { media_parameters, .. } if media_parameters == expected)
            );
        }
        let mut long = vec![0xd2, 1, 0x80, 1];
        long.extend([0; 128]);
        assert_eq!(
            classify_parameters(&long).unwrap(),
            MediaParameters::NonEmpty
        );
        for field in [
            &[0xd2, 1, 2, 0][..],
            &[0xd2, 1, 0x80],
            &[0xd0, 1, 0],
            &[0xd2, 1, 0, 0xd2, 1, 0],
            &[0xd2, 1, 1, 1, 0xd2, 1, 0],
            &[0xd2, 1, 0, 0xd2, 1, 1, 0],
        ] {
            assert!(classify_parameters(field).is_err());
            assert!(decode(5, &[&screen[..], field].concat()).is_err());
        }
        assert_eq!(
            decode(5, &[24, 1, 0xd2, 1, 1, 0]).unwrap(),
            Event::MediaParametersChanged(MediaParameters::NonEmpty)
        );
    }

    #[test]
    fn media_parameter_updates_are_not_ordinary_resizes_or_receipts() {
        for config in [1, 4, 12, 99] {
            for ack in [0, 1] {
                assert_eq!(
                    decode(5, &[24, config, 32, ack, 0xd2, 1, 0]).unwrap(),
                    Event::MediaParametersChanged(MediaParameters::Empty)
                );
            }
        }
        assert_eq!(decode(5, &[24, 3, 32, 1]).unwrap(), Event::Hidden);
        assert_eq!(
            decode(5, &[16, 1, 24, 1, 0xd2, 1, 0]).unwrap(),
            Event::Other
        );
        assert!(decode(5, &[24, 1, 0xd0, 1, 0]).is_err());
    }

    #[test]
    fn lock_privacy_and_permission_are_not_success_signals() {
        assert_eq!(decode(1, &[48, 7]).unwrap(), Event::Handshake);
        for state in [0, 1, 2, 3, 4, 5, 1000] {
            let msg = pb::ScreenPermission { state: Some(state) };
            assert_eq!(
                decode(56, &msg.encode_to_vec()).unwrap(),
                Event::Permission(state)
            );
        }
        for kind in [2, 6] {
            assert_eq!(decode(15, &[8, kind, 48, 1]).unwrap(), Event::Locked);
        }
        assert_eq!(decode(15, &[8, 4, 48, 1]).unwrap(), Event::Private);
        assert_eq!(decode(15, &[8, 4, 48, 0]).unwrap(), Event::Other);
        assert_eq!(decode(15, &[8, 5]).unwrap(), Event::Disconnected);
        assert!(decode(56, &[24, 0x80]).is_err());
    }
}
