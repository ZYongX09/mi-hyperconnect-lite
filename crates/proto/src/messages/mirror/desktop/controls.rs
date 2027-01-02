//! Borrow control fields for classification. Do not materialize application data or a capability map.
use super::ControlKind;
use crate::Result;
use anyhow::ensure;
use prost::encoding::{DecodeContext, WireType, decode_key, decode_varint, skip_field};

fn event_number(mut bytes: &[u8]) -> Result<Option<u32>> {
    let mut event = None;
    while !bytes.is_empty() {
        let (tag, wire) = decode_key(&mut bytes)?;
        if tag == 2 {
            ensure!(
                wire == WireType::Varint && event.is_none(),
                "ambiguous simple event"
            );
            event = Some(u32::try_from(decode_varint(&mut bytes)?)?);
        } else {
            skip_field(wire, tag, &mut bytes, DecodeContext::default())?;
        }
    }
    Ok(event)
}

pub(super) fn simple(bytes: &[u8]) -> ControlKind {
    use ControlKind::*;
    match event_number(bytes) {
        Err(_) => BadEvent,
        Ok(None) => NoEvent,
        Ok(Some(code)) => match code {
            0 => RunApp,
            1 => GetAppData,
            2 => RunCloud,
            3 => FilesTitle,
            4 => NotesTitle,
            5 => RecentFiles,
            6 => Wallpaper,
            7 => RunFailed,
            8 => AppLocked,
            9 => RunAppV2,
            10 => QueryHotspot,
            11 => PhoneTimeout,
            12 => RelayState,
            13 => WifiStatus,
            14 => MccTips,
            15 => SyncReply,
            16 => HandoffPrepare,
            17 => HandoffReply,
            36 => ScreenButton,
            _ => Simple,
        },
    }
}

fn field<'a>(bytes: &mut &'a [u8]) -> Result<(u32, &'a [u8])> {
    let (tag, wire) = decode_key(bytes)?;
    ensure!(
        wire == WireType::LengthDelimited,
        "unsupported capability field"
    );
    let len = usize::try_from(decode_varint(bytes)?)?;
    let Some((value, rest)) = bytes.split_at_checked(len) else {
        anyhow::bail!("truncated capability field")
    };
    *bytes = rest;
    Ok((tag, value))
}

pub(super) fn features(mut bytes: &[u8]) -> Result<ControlKind> {
    let mut result = ControlKind::FunctionStatus;
    while !bytes.is_empty() {
        let (tag, mut entry) = field(&mut bytes)?;
        ensure!(tag == 1, "unsupported capability entry");
        let (mut key, mut value) = (None, None);
        while !entry.is_empty() {
            let (tag, text) = field(&mut entry)?;
            let target = match tag {
                1 => &mut key,
                2 => &mut value,
                _ => anyhow::bail!("unsupported capability member"),
            };
            ensure!(target.is_none(), "duplicate capability member");
            *target = Some(std::str::from_utf8(text)?);
        }
        if key == Some("com.xiaomi.mirror") {
            ensure!(
                result == ControlKind::FunctionStatus,
                "duplicate mirror entry"
            );
            result = if value.is_some_and(|v| v.contains("app_drag_drop")) {
                ControlKind::DragCapability
            } else {
                ControlKind::MirrorFeatures
            };
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{
        super::{Event, decode_observed},
        ControlKind::*,
    };

    #[test]
    fn simple_ids_are_not_relay_subtypes_or_implicit_commands() {
        for (code, expected) in [
            (0, RunApp),
            (1, GetAppData),
            (2, RunCloud),
            (3, FilesTitle),
            (4, NotesTitle),
            (5, RecentFiles),
            (6, Wallpaper),
            (7, RunFailed),
            (9, RunAppV2),
            (10, QueryHotspot),
            (14, MccTips),
            (120, Simple),
        ] {
            assert_eq!(
                decode_observed(18, &[16, code, 32, 2]).unwrap(),
                (Event::Other, expected)
            );
        }
        assert_eq!(
            decode_observed(18, &[16, 16, 32, 2]).unwrap().1,
            HandoffPrepare
        );
        assert_eq!(decode_observed(18, &[32, 2]).unwrap().1, NoEvent);
        for malformed in [
            &[16, 16, 16, 2][..],
            &[16, 0x80],
            &[16, 0x90, 0x80, 0x80, 0x80, 0x10],
            &[18, 0],
        ] {
            assert_eq!(decode_observed(18, malformed).unwrap().1, BadEvent);
        }
    }

    #[test]
    fn capability_is_scoped_to_one_key_and_never_opens_a_screen() {
        let field = |tag, text: &[u8]| [&[tag, text.len() as u8][..], text].concat();
        let key = field(10, b"com.xiaomi.mirror");
        let value = field(18, b"other,app_drag_drop");
        let entry = field(10, &[value.clone(), key.clone()].concat());
        let unrelated = field(10, &[field(10, b"other"), value].concat());
        let check = |bytes: &[u8]| {
            let (event, kind) = decode_observed(64, bytes).unwrap();
            assert_eq!(event, Event::Other);
            kind
        };
        assert_eq!(check(&unrelated), FunctionStatus);
        assert_eq!(check(&[unrelated, entry.clone()].concat()), DragCapability);
        assert_eq!(
            check(&field(
                10,
                &[key.clone(), field(18, b"APP_DRAG_DROP")].concat()
            )),
            MirrorFeatures
        );
        assert_eq!(check(&[entry.clone(), entry.clone()].concat()), BadFeatures);
        assert_eq!(check(&[entry, vec![10, 5, 1]].concat()), BadFeatures);
        assert_eq!(check(&field(10, &[key.clone(), key].concat())), BadFeatures);
        assert_eq!(check(&[10, 3, 10, 1, 255]), BadFeatures);
    }
}
