use super::*;
use crate::discovery::encode_app_data;
use simple_dns::{
    ResourceRecord,
    rdata::{PTR, SRV, TXT},
};

const LOCAL: Ipv4Addr = Ipv4Addr::new(192, 168, 3, 10);
const PHONE: Ipv4Addr = Ipv4Addr::new(192, 168, 3, 24);
const MASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);

fn answer() -> Packet<'static> {
    let mut packet = Packet::new_reply(0);
    let name = Name::new("Phone._LYRA-MDNS._udp.local.").unwrap();
    let host = Name::new("phone.local.").unwrap();
    let srv = SRV {
        priority: 0,
        weight: 0,
        port: 9,
        target: host.clone(),
    };
    let mut txt = TXT::new();
    let data = encode_app_data("测试手机", 45001, 1);
    for fragment in data.as_bytes().chunks(11) {
        txt.add_attribute("AppDATA", Some(fragment)).unwrap();
    }
    packet.answers.push(ResourceRecord::new(
        Name::new(SERVICE).unwrap(),
        CLASS::IN,
        120,
        RData::PTR(PTR(name.clone())),
    ));
    for (owner, data) in [
        (name.clone(), RData::TXT(txt)),
        (name, RData::SRV(srv)),
        (host, RData::A(PHONE.into())),
    ] {
        packet
            .additional_records
            .push(ResourceRecord::new(owner, CLASS::IN, 120, data).with_cache_flush(true));
    }
    packet
}

fn parse(packet: &Packet<'_>) -> Option<DeviceEndpoint> {
    reply(&packet.build_bytes_vec_compressed().unwrap(), LOCAL, PHONE)
}

#[test]
fn qu_query_has_only_the_lyra_ptr_question() {
    let data = query().unwrap();
    assert_eq!(&data[..12], &[0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        &data[12..],
        b"\x0a_lyra-mdns\x04_udp\x05local\0\0\x0c\x80\x01"
    );
}

#[test]
fn compressed_out_of_order_split_txt_uses_app_port_with_or_without_address() {
    let mut packet = answer();
    let ep = parse(&packet).unwrap();
    assert_eq!(ep.instance, format!("phone.{SERVICE}"));
    assert_eq!(ep.name, "测试手机");
    assert_eq!((ep.ip, ep.port, ep.local_ip), (PHONE, 45001, LOCAL));
    packet.additional_records.pop();
    packet.questions = Packet::parse(&query().unwrap())
        .unwrap()
        .questions
        .into_iter()
        .map(Question::into_owned)
        .collect();
    assert_eq!(parse(&packet), Some(ep));
}

#[test]
fn missing_address_is_not_a_fallback_for_conflicting_or_unrelated_data() {
    let mut packet = answer();
    packet.additional_records[2].rdata = RData::A(LOCAL.into());
    assert!(parse(&packet).is_none());
    for i in 0..3 {
        let mut packet = answer();
        packet.additional_records[i].name = Name::new("other.local.").unwrap();
        assert!(parse(&packet).is_none());
        let mut packet = answer();
        packet.additional_records[i].ttl = 0;
        assert!(parse(&packet).is_none());
    }
    for i in 0..2 {
        let mut packet = answer();
        packet.additional_records.pop();
        packet.additional_records.remove(i);
        assert!(parse(&packet).is_none());
    }
    let mut packet = answer();
    packet.additional_records.pop();
    packet.answers.push(packet.answers[0].clone());
    assert!(parse(&packet).is_none());
    packet.answers.clear();
    assert!(parse(&packet).is_none());
}

#[test]
fn rejects_invalid_headers_goodbyes_and_unusable_app_data() {
    let mut p = answer();
    p.set_id(1);
    assert!(parse(&p).is_none());
    p.set_id(0);
    p.set_flags(PacketFlag::TRUNCATION);
    assert!(parse(&p).is_none());
    p.remove_flags(PacketFlag::TRUNCATION | PacketFlag::RESPONSE);
    assert!(parse(&p).is_none());
    let mut p = answer();
    p.answers[0].ttl = 0;
    assert!(parse(&p).is_none());
    let mut p = answer();
    p.answers[0].class = CLASS::CH;
    assert!(parse(&p).is_none());
    let mut p = answer();
    p.questions.push(Question::new(
        Name::new("_other._udp.local").unwrap(),
        TYPE::PTR.into(),
        CLASS::IN.into(),
        false,
    ));
    assert!(parse(&p).is_none());
    let mut p = answer();
    if let RData::SRV(srv) = &mut p.additional_records[1].rdata {
        srv.port = 0;
    }
    assert!(parse(&p).is_none());
    for value in [
        "invalid".into(),
        encode_app_data("invalid", 0, 1),
        encode_app_data("PC", 45001, 4),
    ] {
        let mut p = answer();
        let mut txt = TXT::new();
        txt.add_attribute("AppData", Some(value.as_bytes()))
            .unwrap();
        p.additional_records[0].rdata = RData::TXT(txt);
        assert!(parse(&p).is_none());
    }
}

#[test]
fn a_missing_address_cannot_relax_the_application_port_check() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut packet = answer();
    packet.additional_records.pop();
    let mut raw = STANDARD.decode(encode_app_data("Phone", 45001, 1)).unwrap();
    for suffix in [&[10][..], &[10, 3, 1, 0, 42], &[10, 3, 1, 0]] {
        raw.extend_from_slice(suffix);
        let mut txt = TXT::new();
        txt.add_attribute("AppData", Some(STANDARD.encode(&raw).as_bytes()))
            .unwrap();
        packet.additional_records[0].rdata = RData::TXT(txt);
        assert!(parse(&packet).is_none());
        raw.truncate(raw.len() - suffix.len());
    }
}

#[test]
fn packet_size_counts_truncation_and_pointer_loops_fail_closed() {
    let mut data = answer().build_bytes_vec_compressed().unwrap();
    for len in 0..data.len() {
        assert!(reply(&data[..len], LOCAL, PHONE).is_none());
    }
    data[12..14].copy_from_slice(&[0xc0, 12]);
    assert!(reply(&data, LOCAL, PHONE).is_none());
    let mut data = answer().build_bytes_vec_compressed().unwrap();
    data.resize(MAX_BYTES + 1, 0);
    assert!(reply(&data, LOCAL, PHONE).is_none());
    data[10..12].copy_from_slice(&u16::MAX.to_be_bytes());
    assert!(reply(&data[..MAX_BYTES], LOCAL, PHONE).is_none());
}

#[test]
fn only_on_link_private_unicast_sources_on_mdns_port() {
    let own_alias = Ipv4Addr::new(192, 168, 3, 11);
    let mut link = Link {
        local: LOCAL,
        mask: MASK,
        own: vec![LOCAL, own_alias],
    };
    assert!(link.accepts(SocketAddrV4::new(PHONE, 5353)));
    assert!(!link.accepts(SocketAddrV4::new(PHONE, 1234)));
    for peer in [
        LOCAL,
        own_alias,
        Ipv4Addr::new(192, 168, 3, 0),
        Ipv4Addr::new(192, 168, 3, 255),
        Ipv4Addr::new(192, 168, 4, 24),
        Ipv4Addr::LOCALHOST,
    ] {
        assert!(!link.accepts(SocketAddrV4::new(peer, 5353)));
    }
    link.mask = Ipv4Addr::new(255, 255, 0, 0);
    assert!(!link.accepts(SocketAddrV4::new(Ipv4Addr::new(192, 168, 49, 2), 5353)));
    link.mask = Ipv4Addr::UNSPECIFIED;
    assert!(!link.accepts(SocketAddrV4::new(PHONE, 5353)));
}

#[test]
fn periodic_does_not_restart_burst_but_manual_and_resume_do() {
    let mut probes = Probes::default();
    let now = Instant::now();
    let wall = SystemTime::now();
    let mut sent = Vec::new();
    for second in (0..=120).step_by(3) {
        let elapsed = Duration::from_secs(second);
        if probes.due(now + elapsed, wall + elapsed, false) {
            sent.push(second);
        }
    }
    assert_eq!(sent, [0, 3, 6, 9, 12, 15, 18, 21, 30, 39, 48, 57, 117]);
    let at = now + Duration::from_secs(121);
    let wall = wall + Duration::from_secs(121);
    assert!(probes.due(at, wall, true));
    assert!(!probes.due(at, wall, false));
    assert!(probes.due(at, wall + Duration::from_secs(20), false));
    probes.reset();
    assert!(probes.due(at, wall, false));
}

#[tokio::test]
async fn reset_aborts_in_flight_work() {
    let mut probes = Probes::default();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    probes.tasks.spawn(async move {
        std::future::pending::<()>().await;
        let _ = tx.send(());
    });
    probes.reset();
    assert!(timeout(Duration::from_secs(1), rx).await.unwrap().is_err());
}
