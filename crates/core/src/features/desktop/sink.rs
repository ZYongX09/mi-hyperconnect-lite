//! Wi-Fi Display sink for the single TCP interleaved profile. Never follow a
//! supplied URI: every request and stream stays on the selected CAST peer.
use super::{
    Offer, Outcome,
    rtp::TransportStream,
    rtsp::{self, Item, Result, TCP, control, send},
};
use std::{collections::BTreeSet, net::Ipv4Addr, time::Duration};
use tokio::io::{AsyncBufRead, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

const OK: &str = "RTSP/1.0 200 OK";
const GET: &str = "GET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0";
const SET: &str = "SET_PARAMETER rtsp://localhost/wfd1.0 RTSP/1.0";
const PORTS: &str = "RTP/AVP/TCP;interleaved mode=play";
// Constrained baseline AVC, level 3.2, CEA 640x480p60 / 1280x720p30.
const AVC: &str = "28 00 01 02 00000021 00000000 00000000 00 0000 0000 00 none none";

fn questions(query: &str) -> Result<Offer> {
    let mut names = BTreeSet::new();
    let mut offer = Offer::default();
    for name in query.lines() {
        if name.is_empty()
            || name.len() > 96
            || names.len() >= 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || !names.insert(name)
        {
            return Err(Outcome::NotWfd);
        }
        match name {
            "wfd_mpt_enable" => offer.mpt = true,
            "wfd_tcp_multi_session_enable" => offer.multi = true,
            "wfd_content_SP_protection" | "wfd_content_protection" => offer.protection = true,
            "wfd_support_secure_win" => offer.secure_window = true,
            "wfd_mirror_control_enable" => offer.control = true,
            _ if answer_for(name).is_err() => offer.other = true,
            _ => {}
        }
    }
    if names.is_empty() {
        return Err(Outcome::NotWfd);
    }
    offer.tcp_video = [
        "wfd_video_formats",
        "wfd_tcp_enable",
        "wfd_client_rtp_ports",
    ]
    .iter()
    .all(|name| names.contains(name));
    Ok(offer)
}

fn answer_for(name: &str) -> Result<Option<&'static str>> {
    Ok(Some(match name {
        "wfd_tcp_enable" | "wfd_dynamic_video_enable" => return Ok(None),
        "wfd_video_formats" => AVC,
        "wfd_video_enctype" => "0 0",
        "wfd_video_gamuttype" => "1 1",
        "wfd_client_rtp_ports" => PORTS,
        "wfd_video_bitrate" => "4000000",
        "wfd_audio_codecs"
        | "wfd_audio_codecs_v2"
        | "wfd_3d_video_formats"
        | "wfd_uibc_capability"
        | "wfd_display_edid"
        | "wfd_standby_resume_capability"
        | "wfd_slice_codec"
        | "wfd_current_video_info" => "none",
        "wfd_connector_type" => "07",
        // MPT, multi-session, content protection and unknown vendor extensions
        // require a different implementation. Do not offer a fallback.
        _ => return Err(Outcome::UnsupportedProfile),
    }))
}

fn capabilities(query: &str) -> Result<String> {
    if !questions(query)?.tcp_video {
        return Err(Outcome::UnsupportedProfile);
    }
    let mut answer = String::new();
    for name in query.lines() {
        if let Some(value) = answer_for(name)? {
            answer.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    Ok(answer)
}

fn validate_selection(body: &str, url: &str) -> Result<()> {
    let mut fields = BTreeSet::new();
    for line in body.lines() {
        let (key, value) = line.split_once(": ").ok_or(Outcome::NotWfd)?;
        if !fields.insert(key) {
            return Err(Outcome::NotWfd);
        }
        match key {
            "wfd_video_formats" => {
                let f: Vec<_> = value.split_ascii_whitespace().collect();
                if f.len() != 13
                    || !matches!(f[0], "28" | "00")
                    || f[1..4] != ["00", "01", "02"]
                    || !matches!(f[4], "00000001" | "00000020")
                    || f[5..]
                        != [
                            "00000000", "00000000", "00", "0000", "0000", "00", "none", "none",
                        ]
                {
                    return Err(Outcome::UnsupportedProfile);
                }
            }
            "wfd_video_enctype" | "wfd_slice_codec" if value == "0" => {}
            "wfd_video_gamuttype" if value == "1" => {}
            "wfd_platform_type" if value == "1" => {}
            "wfd_presentation_URL" if value.strip_suffix(" none") == Some(url) => {}
            "wfd_client_rtp_ports" if value == PORTS => {}
            "wfd_video_bitrate"
                if value
                    .parse::<u32>()
                    .is_ok_and(|v| (1..=4_000_000).contains(&v)) => {}
            "wfd_audio_codecs" | "wfd_audio_codecs_v2" if value == "none" => {}
            _ => return Err(Outcome::UnsupportedProfile),
        }
    }
    if !fields.contains("wfd_video_formats") || !fields.contains("wfd_presentation_URL") {
        return Err(Outcome::NotWfd);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Trigger,
    Teardown,
}

pub(super) struct Playback {
    url: String,
    session: String,
    last_request: u32,
}

async fn read_query(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<rtsp::Message> {
    let options = control(input).await?;
    if !options.is_options() {
        return Err(Outcome::NotWfd);
    }
    send(
        output,
        OK,
        options.seq,
        "Public: org.wfa.wfd1.0, GET_PARAMETER, SET_PARAMETER\r\n",
        "",
    )
    .await?;
    send(
        output,
        "OPTIONS * RTSP/1.0",
        1,
        "Require: org.wfa.wfd1.0\r\n",
        "",
    )
    .await?;
    let reply = control(input).await?;
    reply.expect_ok(1)?;
    let public = reply.header("public").ok_or(Outcome::NotWfd)?;
    if !["org.wfa.wfd1.0", "SETUP", "PLAY"]
        .iter()
        .all(|method| public.split(',').any(|v| v.trim() == *method))
    {
        return Err(Outcome::UnsupportedProfile);
    }
    let query = control(input).await?;
    if query.start != GET || query.seq <= options.seq {
        return Err(Outcome::NotWfd);
    }
    Ok(query)
}

pub(super) async fn inspect(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<Offer> {
    let query = read_query(input, output).await?;
    questions(&query.body)
}

pub(super) async fn setup(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    peer: Ipv4Addr,
) -> Result<Playback> {
    let query = read_query(input, output).await?;
    let answer = capabilities(&query.body).map_err(|e| match e {
        Outcome::UnsupportedProfile => Outcome::UnsupportedQuery,
        other => other,
    })?;
    send(output, OK, query.seq, "", &answer).await?;
    let url = format!("rtsp://{peer}/wfd1.0/streamid=0");
    let select = control(input).await?;
    if select.start != SET || select.seq <= query.seq {
        return Err(Outcome::NotWfd);
    }
    validate_selection(&select.body, &url).map_err(|e| match e {
        Outcome::UnsupportedProfile => Outcome::UnsupportedSelection,
        other => other,
    })?;
    send(output, OK, select.seq, "", "").await?;
    let trigger = control(input).await?;
    if trigger.seq <= select.seq
        || trigger.start != SET
        || trigger.body.trim_end() != "wfd_trigger_method: SETUP"
    {
        return Err(Outcome::UnsupportedProfile);
    }
    send(output, OK, trigger.seq, "", "").await?;
    send(
        output,
        &format!("SETUP {url} RTSP/1.0"),
        2,
        &format!("Transport: {TCP}\r\n"),
        "",
    )
    .await?;
    let setup = control(input).await?;
    setup.expect_ok(2)?;
    setup.check_transport()?;
    let session = setup.session()?.to_owned();
    send(
        output,
        &format!("PLAY {url} RTSP/1.0"),
        3,
        &format!("Session: {session}\r\n"),
        "",
    )
    .await?;
    let play = control(input).await?;
    play.expect_ok(3)?;
    if play.header("session").is_some() && play.session()? != session {
        return Err(Outcome::NotWfd);
    }
    Ok(Playback {
        url,
        session,
        last_request: trigger.seq,
    })
}

impl Playback {
    pub(super) async fn receive(
        &self,
        input: &mut (impl AsyncBufRead + Unpin),
        output: &mut (impl AsyncWrite + Unpin),
        player: &mut (impl AsyncWrite + Unpin),
    ) -> Result<Stop> {
        let mut ts = TransportStream::default();
        let mut last_request = self.last_request;
        // A keepalive or repeated RTP packet is not evidence of fresh media.
        let mut last_media = tokio::time::Instant::now();
        loop {
            let item =
                tokio::time::timeout_at(last_media + Duration::from_secs(10), rtsp::read(input))
                    .await
                    .map_err(|_| Outcome::MediaUnreachable)??;
            match item {
                Item::Packet(0, data) => {
                    if let Some(payload) =
                        ts.push(&data).map_err(|_| Outcome::UnsupportedProfile)?
                    {
                        timeout(Duration::from_secs(2), player.write_all(payload))
                            .await
                            .map_err(|_| Outcome::PlayerFailed)?
                            .map_err(|_| Outcome::PlayerFailed)?;
                        last_media = tokio::time::Instant::now();
                    }
                }
                Item::Packet(1, _) => {}
                Item::Packet(_, _) => return Err(Outcome::UnsupportedProfile),
                Item::Control(message) => {
                    message.require_plain_profile()?;
                    if message.seq <= last_request
                        || (message.header("session").is_some()
                            && message.session()? != self.session)
                    {
                        return Err(Outcome::NotWfd);
                    }
                    last_request = message.seq;
                    let stop = if message.start == SET
                        && message.body.trim_end() == "wfd_trigger_method: TEARDOWN"
                    {
                        Some(Stop::Trigger)
                    } else if message.start == format!("TEARDOWN {} RTSP/1.0", self.url)
                        && message.body.is_empty()
                    {
                        Some(Stop::Teardown)
                    } else if message.start == GET && message.body.is_empty() {
                        None
                    } else {
                        return Err(Outcome::UnsupportedProfile);
                    };
                    timeout(
                        Duration::from_secs(1),
                        send(output, OK, message.seq, "", ""),
                    )
                    .await
                    .map_err(|_| Outcome::MediaUnreachable)??;
                    if let Some(reason) = stop {
                        return Ok(reason);
                    }
                }
            }
        }
    }

    pub(super) async fn teardown(&self, output: &mut (impl AsyncWrite + Unpin)) {
        let _ = timeout(
            Duration::from_millis(400),
            send(
                output,
                &format!("TEARDOWN {} RTSP/1.0", self.url),
                4,
                &format!("Session: {}\r\n", self.session),
                "",
            ),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "rtsp://192.168.1.20/wfd1.0/streamid=0";
    const QUERY: &str = "wfd_video_formats\r\nwfd_client_rtp_ports\r\nwfd_tcp_enable\r\n";

    #[test]
    fn no_fallback_for_protected_or_different_transports() {
        for field in [
            "wfd_content_SP_protection",
            "wfd_mpt_enable",
            "wfd_tcp_multi_session_enable",
            "unknown",
        ] {
            assert_eq!(
                capabilities(&format!("{QUERY}{field}\r\n")),
                Err(Outcome::UnsupportedProfile)
            );
        }
        assert!(capabilities("wfd_video_formats\r\n").is_err());
        assert!(capabilities(QUERY).unwrap().contains(PORTS));
    }

    #[test]
    fn rejects_foreign_presentation_url_or_unsupported_selection() {
        let selection = format!(
            "wfd_video_formats: {}\r\nwfd_presentation_URL: {SOURCE} none\r\n",
            AVC.replace("00000021", "00000020")
        );
        assert!(validate_selection(&selection, SOURCE).is_ok());
        for other in [
            selection.replace("192.168.1.20", "192.168.1.21"),
            selection.replace("streamid=0", "streamid=1"),
            selection.replace("00000020", "00000080"),
            format!("{selection}wfd_content_SP_protection: required\r\n"),
        ] {
            assert!(validate_selection(&other, SOURCE).is_err());
        }
    }

    async fn dialogue(transport: &str) -> Vec<u8> {
        dialogue_with(transport, QUERY, "").await
    }

    async fn dialogue_with(transport: &str, query: &str, extra: &str) -> Vec<u8> {
        let mut wire = Vec::new();
        send(
            &mut wire,
            "OPTIONS * RTSP/1.0",
            7,
            "Require: org.wfa.wfd1.0\r\n",
            "",
        )
        .await
        .unwrap();
        send(
            &mut wire,
            OK,
            1,
            "Public: org.wfa.wfd1.0, SETUP, PLAY\r\n",
            "",
        )
        .await
        .unwrap();
        send(&mut wire, GET, 8, "", query).await.unwrap();
        let selection = format!(
            "wfd_video_formats: {}\r\nwfd_presentation_URL: {SOURCE} none\r\n{extra}",
            AVC.replace("00000021", "00000020")
        );
        send(&mut wire, SET, 9, "", &selection).await.unwrap();
        send(&mut wire, SET, 10, "", "wfd_trigger_method: SETUP\r\n")
            .await
            .unwrap();
        send(
            &mut wire,
            OK,
            2,
            &format!("Transport: {transport}\r\nSession: test;timeout=30\r\n"),
            "",
        )
        .await
        .unwrap();
        send(&mut wire, OK, 3, "Session: test\r\n", "")
            .await
            .unwrap();
        wire
    }

    #[tokio::test]
    async fn authentication_on_the_first_request_never_gets_a_plain_reply() {
        use rtsp::Authentication::{MiPlay, Mixed, Rtsp};
        for (header, kind) in [
            ("AuthMsg", MiPlay),
            ("authAlgorithmTypes", MiPlay),
            ("AUTHKEYTYPE", MiPlay),
            ("WWW-Authenticate", Rtsp),
            ("authMsg: test-only\r\nProxy-Authenticate", Mixed),
        ] {
            let wire = format!(
                "OPTIONS * RTSP/1.0\r\nCSeq: 7\r\nRequire: org.wfa.wfd1.0\r\n{header}: test-only\r\n\r\n"
            );
            let mut out = Vec::new();
            assert_eq!(
                inspect(&mut wire.as_bytes(), &mut out).await,
                Err(Outcome::MediaAuthentication(kind))
            );
            assert_eq!(
                setup(&mut wire.as_bytes(), &mut out, Ipv4Addr::LOCALHOST)
                    .await
                    .err(),
                Some(Outcome::MediaAuthentication(kind))
            );
            assert!(out.is_empty());
        }
    }

    #[tokio::test]
    async fn later_authentication_stops_before_the_next_step() {
        use rtsp::Authentication::{MiPlay, Rtsp};
        for (reply, kind) in [
            ("RTSP/1.0 401 Unauthorized\r\nCSeq: 1\r\n\r\n", Rtsp),
            (
                "RTSP/1.0 407 Proxy Authentication Required\r\nCSeq: 1\r\n\r\n",
                Rtsp,
            ),
            (
                "RTSP/1.0 200 OK\r\nCSeq: 1\r\nAuthMsgAck: test-only\r\n\r\n",
                MiPlay,
            ),
        ] {
            let wire =
                format!("OPTIONS * RTSP/1.0\r\nCSeq: 7\r\nRequire: org.wfa.wfd1.0\r\n\r\n{reply}");
            let mut out = Vec::new();
            assert_eq!(
                setup(&mut wire.as_bytes(), &mut out, Ipv4Addr::LOCALHOST)
                    .await
                    .err(),
                Some(Outcome::MediaAuthentication(kind))
            );
            let mut sent = out.as_slice();
            control(&mut sent).await.unwrap().expect_ok(7).unwrap();
            assert!(control(&mut sent).await.unwrap().is_options());
            assert!(sent.is_empty());
        }
        let wire = String::from_utf8(dialogue(TCP).await)
            .unwrap()
            .replace("Transport: ", "AuthMsg: test-only\r\nTransport: ");
        let mut out = Vec::new();
        assert_eq!(
            setup(
                &mut wire.as_bytes(),
                &mut out,
                Ipv4Addr::new(192, 168, 1, 20)
            )
            .await
            .err(),
            Some(Outcome::MediaAuthentication(MiPlay))
        );
        assert!(!String::from_utf8(out).unwrap().contains("PLAY "));
    }

    #[tokio::test]
    async fn inspect_stops_before_capability_reply_even_with_pipelined_selection() {
        let query = format!(
            "{QUERY}wfd_video_enctype\r\nwfd_video_gamuttype\r\nwfd_video_bitrate\r\nwfd_dynamic_video_enable\r\nwfd_audio_codecs_v2\r\nwfd_current_video_info\r\nwfd_standby_resume_capability\r\nwfd_tcp_multi_session_enable\r\nwfd_content_SP_protection\r\nwfd_support_secure_win\r\nwfd_mirror_control_enable\r\n"
        );
        let wire = dialogue_with(TCP, &query, "").await;
        let mut input = wire.as_slice();
        let mut out = Vec::new();
        let offer = inspect(&mut input, &mut out).await.unwrap();
        assert_eq!(
            offer,
            Offer {
                tcp_video: true,
                multi: true,
                protection: true,
                secure_window: true,
                control: true,
                ..Offer::default()
            }
        );
        assert!(input.starts_with(SET.as_bytes()));
        let mut output = out.as_slice();
        control(&mut output).await.unwrap().expect_ok(7).unwrap();
        assert!(control(&mut output).await.unwrap().is_options());
        assert!(output.is_empty());
        assert!(capabilities(&query).is_err());
    }

    #[test]
    fn classify_only_bounded_parameter_names_not_values() {
        assert_eq!(
            questions(QUERY).unwrap(),
            Offer {
                tcp_video: true,
                ..Offer::default()
            }
        );
        let offer = questions("wfd_mpt_enable\r\nx-new-feature\r\n").unwrap();
        assert!(offer.mpt && offer.other && !offer.tcp_video);
        for invalid in [
            "",
            "\r\n",
            "wfd_video_formats: none\r\n",
            "wfd_video_formats\nwfd_video_formats",
            "not a name",
        ] {
            assert_eq!(questions(invalid), Err(Outcome::NotWfd));
        }
        assert!(questions(&"a".repeat(97)).is_err());
        let many = (0..65).map(|i| format!("field{i}\r\n")).collect::<String>();
        assert!(questions(&many).is_err());
    }

    #[tokio::test]
    async fn incompatible_queries_and_selections_stop_before_setup() {
        let peer = Ipv4Addr::new(192, 168, 1, 20);
        for (query, extra, expected) in [
            (
                format!("{QUERY}wfd_content_SP_protection\r\nwfd_tcp_multi_session_enable\r\n"),
                "",
                Outcome::UnsupportedQuery,
            ),
            (
                format!("{QUERY}wfd_mpt_enable\r\n"),
                "",
                Outcome::UnsupportedQuery,
            ),
            (
                QUERY.to_owned(),
                "wfd_video_enctype: 1\r\n",
                Outcome::UnsupportedSelection,
            ),
            (
                QUERY.to_owned(),
                "wfd_content_protection: required\r\n",
                Outcome::UnsupportedSelection,
            ),
        ] {
            let wire = dialogue_with(TCP, &query, extra).await;
            let mut out = Vec::new();
            assert_eq!(
                setup(&mut wire.as_slice(), &mut out, peer).await.err(),
                Some(expected)
            );
            let sent = String::from_utf8(out).unwrap();
            assert!(!sent.contains("SETUP ") && !sent.contains("PLAY "));
            if expected == Outcome::UnsupportedQuery {
                assert!(!sent.contains("wfd_video_formats:"));
            }
        }
    }

    #[tokio::test]
    async fn native_avc_fields_and_trailing_separator_are_supported() {
        let capabilities = capabilities(&format!(
            "{QUERY}wfd_video_enctype\r\nwfd_video_gamuttype\r\nwfd_dynamic_video_enable\r\n"
        ))
        .unwrap();
        assert!(capabilities.contains("wfd_video_enctype: 0 0\r\n"));
        assert!(capabilities.contains("wfd_video_gamuttype: 1 1\r\n"));
        let avc = format!(
            "wfd_video_formats: {}\r\nwfd_presentation_URL: {SOURCE} none\r\nwfd_video_enctype: 0\r\nwfd_video_gamuttype: 1\r\nwfd_slice_codec: 0\r\nwfd_platform_type: 1\r\n",
            AVC.replace("00000021", "00000020")
        );
        assert!(validate_selection(&avc, SOURCE).is_ok());
        for different in [
            avc.replace("enctype: 0", "enctype: 1"),
            avc.replace("gamuttype: 1", "gamuttype: 2"),
            avc.replace("slice_codec: 0", "slice_codec: 1"),
        ] {
            assert!(validate_selection(&different, SOURCE).is_err());
        }
        let wire = dialogue(&format!("{TCP};")).await;
        let peer = Ipv4Addr::new(192, 168, 1, 20);
        let session = setup(&mut wire.as_slice(), &mut Vec::new(), peer)
            .await
            .unwrap();
        for (request, seq, id) in [(GET, 10, "test"), (GET, 11, "other")] {
            let mut wire = Vec::new();
            send(&mut wire, request, seq, &format!("Session: {id}\r\n"), "")
                .await
                .unwrap();
            let mut out = Vec::new();
            assert_eq!(
                session
                    .receive(&mut wire.as_slice(), &mut out, &mut Vec::new())
                    .await,
                Err(Outcome::NotWfd)
            );
            assert!(out.is_empty());
        }
        let mut wire = Vec::new();
        send(
            &mut wire,
            &format!("TEARDOWN {SOURCE} RTSP/1.0"),
            11,
            "Session: test\r\n",
            "",
        )
        .await
        .unwrap();
        let mut out = Vec::new();
        assert_eq!(
            session
                .receive(&mut wire.as_slice(), &mut out, &mut Vec::new())
                .await,
            Ok(Stop::Teardown)
        );
        assert_eq!(out, b"RTSP/1.0 200 OK\r\nCSeq: 11\r\n\r\n");
    }

    #[tokio::test]
    async fn authentication_during_playback_stops_before_queued_video() {
        let peer = Ipv4Addr::new(192, 168, 1, 20);
        let wire = dialogue(TCP).await;
        let session = setup(&mut wire.as_slice(), &mut Vec::new(), peer)
            .await
            .unwrap();
        let mut data = Vec::new();
        send(
            &mut data,
            GET,
            11,
            "Session: test\r\nAuthMsg: synthetic\r\n",
            "",
        )
        .await
        .unwrap();
        data.extend_from_slice(b"$\x00\x00\x04data");
        let mut input = data.as_slice();
        let mut out = Vec::new();
        let mut player = Vec::new();
        assert_eq!(
            session.receive(&mut input, &mut out, &mut player).await,
            Err(Outcome::MediaAuthentication(rtsp::Authentication::MiPlay))
        );
        assert!(input.starts_with(b"$") && out.is_empty() && player.is_empty());
    }

    #[tokio::test]
    async fn only_selected_tcp_session_can_play_and_forward_ts() {
        let peer = Ipv4Addr::new(192, 168, 1, 20);
        for other in [
            "RTP/AVP/UDP;unicast",
            "RTP/AVP/TCP;interleaved=2-3",
            "RTP/AVP/TCP;interleaved=0-1;extra",
            "RTP/AVP/TCP;interleaved=0-1;;",
        ] {
            let mut out = Vec::new();
            let other = dialogue(other).await;
            assert!(matches!(
                setup(&mut other.as_slice(), &mut out, peer).await,
                Err(Outcome::UnsupportedTransport)
            ));
            assert!(!String::from_utf8(out).unwrap().contains("PLAY "));
        }
        let mut out = Vec::new();
        let wire = dialogue(TCP).await;
        let session = setup(&mut wire.as_slice(), &mut out, peer).await.unwrap();
        let sent = String::from_utf8(out).unwrap();
        assert!(sent.contains("OPTIONS * RTSP/1.0\r\nCSeq: 1"));
        assert!(sent.contains(&format!("SETUP {SOURCE} RTSP/1.0\r\nCSeq: 2")));
        assert!(sent.contains(&format!(
            "PLAY {SOURCE} RTSP/1.0\r\nCSeq: 3\r\nSession: test"
        )));
        let mut frame = vec![b'$', 0, 0, 200, 0x80, 33, 0, 1, 0, 0, 0, 0, 0, 0, 0, 8];
        let mut ts = [0xff; 188];
        ts[..4].copy_from_slice(&[0x47, 1, 0, 0x10]);
        frame.extend(ts);
        frame.extend_from_slice(b"$\x01\x00\x04abcd");
        send(
            &mut frame,
            SET,
            11,
            "Session: test\r\n",
            "wfd_trigger_method: TEARDOWN\r\n",
        )
        .await
        .unwrap();
        let mut player = Vec::new();
        let mut replies = Vec::new();
        session
            .receive(&mut frame.as_slice(), &mut replies, &mut player)
            .await
            .unwrap();
        assert_eq!(player, ts);
        session.teardown(&mut replies).await;
        assert!(
            String::from_utf8(replies)
                .unwrap()
                .contains(&format!("TEARDOWN {SOURCE} RTSP/1.0"))
        );
    }
}
