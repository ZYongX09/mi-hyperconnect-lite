//! P2P Wi-Fi Direct medium negotiation messages backed by `crates/hyperclix-proto/proto/lyra.proto`.
use crate::Result;
use crate::wire::lyra as pb;
use anyhow::{Context, ensure};
use prost::Message as _;
use std::net::Ipv4Addr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeMedium {
    P2p,
    Lan,
}

impl UpgradeMedium {
    pub fn value(self) -> u64 {
        match self {
            Self::P2p => 32,
            Self::Lan => 0x80,
        }
    }

    pub fn is_p2p(self) -> bool {
        self == Self::P2p
    }
}

#[derive(Clone, Debug)]
pub struct WifiInfo {
    pub ssid: String,
    pub password: String,
    pub channel: u32,
    pub kcp_ip: Ipv4Addr,
    pub kcp_port: u16,
    pub client_ip: Option<Ipv4Addr>,
    pub server_mac: String,
}

#[derive(Clone, Debug)]
pub struct UpgradeOffer {
    pub server_id: Vec<u8>,
    pub medium: UpgradeMedium,
    /// Value selected by the phone from the offered `p2p_role_pair` list.
    pub role_pair: Option<u32>,
    pub wifi: WifiInfo,
}

impl UpgradeOffer {
    pub fn decode(data: &[u8]) -> Result<Option<Self>> {
        Self::from_frame(pb::LinkUpgradeFrame::decode(data)?)
    }

    /// Only an authenticated CAST group offer may use this profile. Its MAC hint
    /// is not the peer identity: the new physical link must still authenticate.
    pub fn check_desktop_group(&self) -> std::result::Result<(), DirectRejection> {
        use DirectRejection::*;
        if !self.medium.is_p2p() {
            return Err(OfferMedium);
        }
        if self.role_pair.is_some_and(|role| u64::from(role) != GC_GO) {
            return Err(SelectedRole);
        }
        let wifi = &self.wifi;
        if !wifi.kcp_ip.is_private() {
            return Err(EndpointAddress);
        }
        if wifi.kcp_port == 0 {
            return Err(EndpointPort);
        }
        if !wifi.ssid.starts_with("DIRECT-")
            || wifi.ssid.len() > 32
            || wifi.ssid.chars().any(char::is_control)
        {
            return Err(GroupName);
        }
        let psk = &wifi.password;
        if !((8..=63).contains(&psk.len()) && !psk.chars().any(char::is_control)
            || psk.len() == 64 && psk.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(GroupSecurity);
        }
        if !wifi.server_mac.is_empty() && !group_address(&wifi.server_mac) {
            return Err(ServerAddress);
        }
        Ok(())
    }

    fn from_frame(frame: pb::LinkUpgradeFrame) -> Result<Option<Self>> {
        if frame.upgrade_type() != UpgradeFrameKind::ServerAvailable as u64 {
            return Ok(None);
        }
        let available = frame.server_available.unwrap_or_default();
        let config = available.config.unwrap_or_default();
        let medium = match config.medium() {
            32 => UpgradeMedium::P2p,
            0x80 | 0x100 => UpgradeMedium::Lan,
            other => anyhow::bail!("phone returned unsupported upgrade medium={other}"),
        };
        let (wifi, kcp) = if medium.is_p2p() {
            let wifi = config.wifi.unwrap_or_default();
            let kcp = wifi.kcp.clone().unwrap_or_default();
            (Some(wifi), kcp)
        } else {
            (None, config.lan_kcp.unwrap_or_default())
        };
        let kcp_ip: Ipv4Addr = kcp
            .ip()
            .parse()
            .context("phone returned invalid KCP IPv4")?;
        let kcp_port: u16 = kcp.port().try_into().context("invalid KCP port")?;
        ensure!(
            !kcp_ip.is_unspecified() && kcp_port != 0,
            "phone did not return KCP endpoint"
        );
        let role_pair = if medium.is_p2p()
            && let Some(roles) = &available.roles
        {
            let value = roles
                .entries
                .first()
                .map(|entry| entry.role_pair_type())
                .unwrap_or(0);
            ensure!(value != 0, "phone did not return P2P role pair type");
            Some(value as u32)
        } else {
            None
        };
        let (ssid, password, channel, client_ip, server_mac) = if let Some(wifi) = wifi {
            let ssid = wifi.ssid.unwrap_or_default();
            let password = wifi.password.unwrap_or_default();
            ensure!(
                !ssid.is_empty() && !password.is_empty(),
                "phone did not return P2P join credentials"
            );
            let client_ip = match wifi.client_ip.unwrap_or_default() {
                value if value.is_empty() => None,
                value => Some(
                    value
                        .parse()
                        .context("phone returned invalid static client IPv4")?,
                ),
            };
            let server_mac = wifi.server_mac.unwrap_or_default();
            ensure!(
                !server_mac.is_empty(),
                "phone auth config missing P2P server MAC"
            );
            (
                ssid,
                password,
                wifi.channel.unwrap_or(0),
                client_ip,
                server_mac,
            )
        } else {
            (String::new(), String::new(), 0, None, String::new())
        };
        Ok(Some(Self {
            server_id: available.server_id.unwrap_or_default(),
            medium,
            role_pair,
            wifi: WifiInfo {
                ssid,
                password,
                channel,
                kcp_ip,
                kcp_port,
                client_ip,
                server_mac,
            },
        }))
    }
}

/// Link upgrade frame discriminator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpgradeFrameKind {
    ServerAvailable = 1,
    ServerQuery = 2,
    ClientIntroduction = 3,
    ClientIntroductionAck = 4,
}

impl UpgradeFrameKind {
    pub fn from_u64(value: u64) -> Option<Self> {
        match value {
            1 => Some(Self::ServerAvailable),
            2 => Some(Self::ServerQuery),
            3 => Some(Self::ClientIntroduction),
            4 => Some(Self::ClientIntroductionAck),
            _ => None,
        }
    }
}

/// True when `data` is a client-introduction acknowledgement frame.
pub fn is_client_introduction_ack(data: &[u8]) -> Result<bool> {
    let frame = pb::LinkUpgradeFrame::decode(data)?;
    Ok(frame.upgrade_type() == UpgradeFrameKind::ClientIntroductionAck as u64)
}

/// Extract requested medium from an incoming `ServerQuery` frame, if present.
pub fn query_medium(data: &[u8]) -> Option<u64> {
    let frame = pb::LinkUpgradeFrame::decode(data).ok()?;
    let medium = frame.server_query?.config?.medium();
    (medium != 0).then_some(medium)
}

const GC_GO: u64 = 1;

/// Fixed diagnostics only. No frame bytes, group credentials or identifiers cross IPC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DirectRejection {
    RequestMedium,
    QueryFrame,
    QueryMedium,
    ServerCapability,
    MissingRoles,
    RoleMedium,
    NoCommonRole,
    AmbiguousRoles,
    CandidateNotServer,
    OfferFrame,
    OfferMedium,
    SelectedRole,
    WifiConfig,
    WifiAware,
    MissingEndpoint,
    EndpointAddress,
    EndpointPort,
    GroupName,
    GroupSecurity,
    ServerAddress,
}

fn group_address(mac: &str) -> bool {
    let mut octets = [0; 6];
    let raw = mac.as_bytes();
    let mut compact = [0; 12];
    let digits = match raw.len() {
        12 => raw,
        17 if matches!(raw[2], b':' | b'-') => {
            for (i, chunk) in raw.chunks(3).enumerate() {
                if chunk.len() == 3 && chunk[2] != raw[2] {
                    return false;
                }
                compact[2 * i..2 * i + 2].copy_from_slice(&chunk[..2]);
            }
            &compact
        }
        _ => return false,
    };
    hex::decode_to_slice(digits, &mut octets).is_ok() && octets != [0; 6] && octets[0] & 1 == 0
}

fn compatible_medium(roles: &pb::P2pRolePairs) -> bool {
    // Legacy profiles use 1; current GC/GO profiles repeat the P2P medium (32).
    // Neither value identifies a role. Match the entries themselves below.
    roles.medium.is_none_or(|m| m == UpgradeMedium::P2p.value())
        && matches!(roles.link_medium, None | Some(1 | 32))
}

fn phone_can_host(pair: &pb::P2pRolePairInfo) -> bool {
    pair.role_pair_type == Some(GC_GO) && pair.can_be_server() == 1 && pair.can_be_client() <= 1
}

/// Match the phone's candidate capabilities against the single local GC role.
/// The source may also be capable of joining another device's group.
pub fn check_phone_go_query(data: &[u8]) -> std::result::Result<(), DirectRejection> {
    use DirectRejection::*;
    let frame = pb::LinkUpgradeFrame::decode(data).map_err(|_| QueryFrame)?;
    if frame.upgrade_type() != UpgradeFrameKind::ServerQuery as u64
        || frame.server_available.is_some()
        || frame.client_introduction.is_some()
        || frame.client_introduction_ack.is_some()
    {
        return Err(QueryFrame);
    }
    let q = frame.server_query.ok_or(QueryFrame)?;
    if q.config
        .as_ref()
        .is_none_or(|c| c.medium() != UpgradeMedium::P2p.value())
    {
        return Err(QueryMedium);
    }
    if q.can_be_server() != 1 || q.can_be_client() > 1 {
        return Err(ServerCapability);
    }
    let roles = q.roles.ok_or(MissingRoles)?;
    if !compatible_medium(&roles) {
        return Err(RoleMedium);
    }
    if roles.entries.is_empty() {
        return Err(MissingRoles);
    }
    let mut seen = std::collections::BTreeSet::new();
    for pair in &roles.entries {
        let kind = pair.role_pair_type();
        if !(1..=7).contains(&kind)
            || !seen.insert(kind)
            || pair.can_be_client() > 1
            || pair.can_be_server() > 1
        {
            return Err(AmbiguousRoles);
        }
    }
    let candidate = roles
        .entries
        .iter()
        .find(|pair| pair.role_pair_type() == GC_GO)
        .ok_or(NoCommonRole)?;
    if !phone_can_host(candidate) {
        return Err(CandidateNotServer);
    }
    Ok(())
}

pub fn phone_go_offer(data: &[u8]) -> std::result::Result<UpgradeOffer, DirectRejection> {
    use DirectRejection::*;
    let frame = pb::LinkUpgradeFrame::decode(data).map_err(|_| OfferFrame)?;
    if frame.upgrade_type() != UpgradeFrameKind::ServerAvailable as u64
        || frame.server_query.is_some()
        || frame.client_introduction.is_some()
        || frame.client_introduction_ack.is_some()
    {
        return Err(OfferFrame);
    }
    let available = frame.server_available.ok_or(OfferFrame)?;
    let config = available.config.ok_or(OfferMedium)?;
    if config.medium() != UpgradeMedium::P2p.value() || config.lan_kcp.is_some() {
        return Err(OfferMedium);
    }
    if config.wifi_aware.is_some() {
        return Err(WifiAware);
    }
    // Unlike a query, an explicit selection cannot contain alternatives.
    if let Some(roles) = &available.roles
        && (!compatible_medium(roles)
            || !matches!(roles.entries.as_slice(), [pair] if phone_can_host(pair)))
    {
        return Err(SelectedRole);
    }
    let wifi = config.wifi.ok_or(WifiConfig)?;
    let endpoint = wifi.kcp.ok_or(MissingEndpoint)?;
    let kcp_ip = endpoint
        .ip()
        .parse::<Ipv4Addr>()
        .map_err(|_| EndpointAddress)?;
    if !kcp_ip.is_private() {
        return Err(EndpointAddress);
    }
    let kcp_port = u16::try_from(endpoint.port())
        .ok()
        .filter(|p| *p != 0)
        .ok_or(EndpointPort)?;
    // Linux uses DHCP. A static client hint is not a substitute for the phone endpoint.
    let client_ip = wifi
        .client_ip
        .and_then(|ip| ip.parse::<Ipv4Addr>().ok())
        .filter(Ipv4Addr::is_private);
    let offer = UpgradeOffer {
        server_id: available.server_id.unwrap_or_default(),
        medium: UpgradeMedium::P2p,
        role_pair: available.roles.map(|_| GC_GO as u32),
        wifi: WifiInfo {
            ssid: wifi.ssid.unwrap_or_default(),
            password: wifi.password.unwrap_or_default(),
            channel: wifi.channel.unwrap_or_default(),
            kcp_ip,
            kcp_port,
            client_ip,
            server_mac: wifi.server_mac.unwrap_or_default(),
        },
    };
    offer.check_desktop_group()?;
    Ok(offer)
}

fn client_config(address: &str, medium: UpgradeMedium) -> pb::ClientConfig {
    pb::ClientConfig {
        medium: Some(medium.value()),
        address: Some(address.to_owned()),
    }
}

// Keep the established MiShare wire profile independent of CAST negotiation.
fn gc_only_role_frame() -> pb::P2pRolePairs {
    pb::P2pRolePairs {
        medium: Some(0x20),
        link_medium: Some(1),
        entries: vec![pb::P2pRolePairInfo {
            role_pair_type: Some(GC_GO),
            can_be_client: Some(1),
            client_card_type: Some(0x20),
            client_trans_mode: Some(1),
            server_card_type: Some(0x20),
            server_trans_mode: Some(1),
            ..Default::default()
        }],
    }
}

/// Build a GC-only `ServerQuery` (`can_be_server = false`, `can_be_client = true`).
pub fn query(address: &str, medium: UpgradeMedium) -> Vec<u8> {
    encode_query(address, medium, medium.is_p2p().then(gc_only_role_frame))
}

/// A desktop receiver can only join the ordinary phone GO, not host a group.
pub fn desktop_gc_query(address: &str) -> Vec<u8> {
    let medium = UpgradeMedium::P2p;
    let roles = pb::P2pRolePairs {
        medium: Some(medium.value()),
        link_medium: Some(medium.value()),
        entries: vec![pb::P2pRolePairInfo {
            role_pair_type: Some(GC_GO),
            role_attribute: Some(5),
            can_be_client: Some(1),
            client_card_type: Some(0x20),
            client_trans_mode: Some(1),
            ..Default::default()
        }],
    };
    encode_query(address, medium, Some(roles))
}

fn encode_query(address: &str, medium: UpgradeMedium, roles: Option<pb::P2pRolePairs>) -> Vec<u8> {
    pb::LinkUpgradeFrame {
        upgrade_type: Some(UpgradeFrameKind::ServerQuery as u64),
        server_query: Some(pb::ServerQuery {
            config: Some(client_config(address, medium)),
            can_be_server: None,
            can_be_client: Some(1),
            flag4: medium.is_p2p().then_some(1),
            roles,
        }),
        ..Default::default()
    }
    .encode_to_vec()
}

pub fn introduction(
    device_id: &[u8],
    server_id: &[u8],
    address: &str,
    medium: UpgradeMedium,
) -> Vec<u8> {
    encode_introduction(device_id, Some(server_id), address, medium)
}

pub fn desktop_introduction(device_id: &[u8], server_id: &[u8], address: &str) -> Vec<u8> {
    encode_introduction(
        device_id,
        (!server_id.is_empty()).then_some(server_id),
        address,
        UpgradeMedium::P2p,
    )
}

fn encode_introduction(
    device_id: &[u8],
    server_id: Option<&[u8]>,
    address: &str,
    medium: UpgradeMedium,
) -> Vec<u8> {
    pb::LinkUpgradeFrame {
        upgrade_type: Some(UpgradeFrameKind::ClientIntroduction as u64),
        client_introduction: Some(pb::ClientIntroduction {
            device_id: Some(device_id.to_vec()),
            server_id: server_id.map(<[u8]>::to_vec),
            version: Some(1),
            address: Some(address.to_owned()),
            config: Some(client_config(address, medium)),
        }),
        ..Default::default()
    }
    .encode_to_vec()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpgradeFrame {
    pub kind: u64,
}

impl UpgradeFrame {
    pub fn decode(data: &[u8]) -> Result<Self> {
        Ok(Self {
            kind: pb::LinkUpgradeFrame::decode(data)?.upgrade_type(),
        })
    }

    pub fn kind_enum(&self) -> Option<UpgradeFrameKind> {
        UpgradeFrameKind::from_u64(self.kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hand-written wire fixture, independent of our sender and generated field names.
    const PHONE_QUERY: &[u8] = &[
        8, 2, 26, 26, 10, 2, 8, 32, 16, 1, 24, 0, 32, 1, 42, 14, 8, 32, 16, 32, 26, 8, 8, 1, 16, 5,
        24, 0, 32, 1,
    ];

    fn phone_query() -> pb::LinkUpgradeFrame {
        pb::LinkUpgradeFrame::decode(PHONE_QUERY).unwrap()
    }

    #[test]
    fn server_capability_is_field_four_not_the_role_attribute() {
        assert_eq!(check_phone_go_query(PHONE_QUERY), Ok(()));
        let mut frame = phone_query();
        let role = &mut frame
            .server_query
            .as_mut()
            .unwrap()
            .roles
            .as_mut()
            .unwrap()
            .entries[0];
        assert_eq!(role.role_attribute, Some(5));
        assert_eq!(role.can_be_server, Some(1));
        role.role_attribute = Some(1);
        role.can_be_server = None;
        assert_eq!(
            check_phone_go_query(&frame.encode_to_vec()),
            Err(DirectRejection::CandidateNotServer)
        );
    }

    #[test]
    fn matches_one_common_candidate_not_the_first_or_only_role() {
        let mut frame = phone_query();
        let q = frame.server_query.as_mut().unwrap();
        q.can_be_client = Some(1);
        let roles = q.roles.as_mut().unwrap();
        roles.entries[0].can_be_client = Some(1);
        roles.entries.insert(
            0,
            pb::P2pRolePairInfo {
                role_pair_type: Some(2),
                can_be_client: Some(1),
                ..Default::default()
            },
        );
        assert_eq!(check_phone_go_query(&frame.encode_to_vec()), Ok(()));
        assert_eq!(
            check_phone_go_query(&desktop_gc_query("")),
            Err(DirectRejection::ServerCapability)
        );
    }

    #[test]
    fn rejects_mixed_queries_invalid_modes_and_ambiguous_candidates() {
        use DirectRejection::*;
        assert_eq!(check_phone_go_query(&[0xff]), Err(QueryFrame));
        for (case, expected) in [
            QueryFrame,
            ServerCapability,
            ServerCapability,
            QueryMedium,
            MissingRoles,
            AmbiguousRoles,
            AmbiguousRoles,
            QueryFrame,
            RoleMedium,
            NoCommonRole,
            CandidateNotServer,
            AmbiguousRoles,
            MissingRoles,
        ]
        .into_iter()
        .enumerate()
        {
            let mut frame = phone_query();
            let q = frame.server_query.as_mut().unwrap();
            let roles = q.roles.as_mut().unwrap();
            match case {
                0 => frame.upgrade_type = Some(1),
                1 => q.can_be_client = Some(2),
                2 => q.can_be_server = None,
                3 => q.config.as_mut().unwrap().medium = Some(128),
                4 => roles.entries.clear(),
                5 => roles.entries.push(roles.entries[0]),
                6 => roles.entries[0].role_pair_type = Some(0x100000001),
                7 => frame.server_available = Some(Default::default()),
                8 => roles.link_medium = Some(128),
                9 => roles.entries[0].role_pair_type = Some(4),
                10 => roles.entries[0].can_be_server = Some(0),
                11 => roles.entries[0].can_be_client = Some(2),
                _ => q.roles = None,
            }
            assert_eq!(check_phone_go_query(&frame.encode_to_vec()), Err(expected));
        }
    }

    #[test]
    fn desktop_advertises_gc_only_without_changing_mishare_bytes() {
        let pair = |wire: Vec<u8>| {
            pb::LinkUpgradeFrame::decode(wire.as_slice())
                .unwrap()
                .server_query
                .unwrap()
        };
        let desktop = pair(desktop_gc_query(""));
        assert_eq!(desktop.can_be_client, Some(1));
        assert_eq!(desktop.can_be_server, None);
        assert_eq!(
            desktop.roles.unwrap().encode_to_vec(),
            [8, 32, 16, 32, 26, 10, 8, 1, 16, 5, 24, 1, 40, 32, 48, 1]
        );
        let files = pair(query("", UpgradeMedium::P2p));
        assert_eq!(
            files.roles.unwrap().encode_to_vec(),
            [
                8, 32, 16, 1, 26, 12, 8, 1, 24, 1, 40, 32, 48, 1, 56, 32, 64, 1
            ]
        );
    }

    fn group_offer() -> pb::LinkUpgradeFrame {
        pb::LinkUpgradeFrame {
            upgrade_type: Some(1),
            server_available: Some(pb::ServerAvailable {
                roles: phone_query().server_query.unwrap().roles,
                server_id: Some(vec![1]),
                config: Some(pb::MediumConfig {
                    medium: Some(32),
                    wifi: Some(pb::WifiGroupConfig {
                        ssid: Some("DIRECT-test".into()),
                        password: Some("test-only".into()),
                        server_mac: Some("02:00:00:00:00:01".into()),
                        kcp: Some(pb::KcpEndpoint {
                            ip: Some("192.168.49.1".into()),
                            port: Some(12345),
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn minimal_wire_group_needs_the_kcp_submessage_not_an_address_hint() {
        // Independent of prost's encoder. The network, endpoint and port are synthetic.
        let mut wire = vec![8, 1, 18, 47, 10, 45, 8, 32, 42, 41, 10, 8];
        wire.extend_from_slice(b"DIRECT-x");
        wire.extend_from_slice(&[18, 9]);
        wire.extend_from_slice(b"test-only");
        wire.extend_from_slice(&[40, 6, 66, 16, 10, 11]);
        wire.extend_from_slice(b"10.20.30.40");
        wire.extend_from_slice(&[16, 185, 96]);
        let offer = phone_go_offer(&wire).unwrap();
        assert_eq!(offer.wifi.kcp_ip, Ipv4Addr::new(10, 20, 30, 40));
        assert_eq!(offer.wifi.kcp_port, 12345);
        assert!(offer.server_id.is_empty() && offer.wifi.server_mac.is_empty());
        assert_eq!(offer.wifi.client_ip, None);
        wire[33] = 58;
        assert_eq!(
            phone_go_offer(&wire).err(),
            Some(DirectRejection::MissingEndpoint)
        );
    }

    #[test]
    fn desktop_omits_absent_server_id_without_losing_the_local_identity() {
        let decode = |bytes: Vec<u8>| {
            pb::LinkUpgradeFrame::decode(bytes.as_slice())
                .unwrap()
                .client_introduction
                .unwrap()
        };
        let desktop = decode(desktop_introduction(b"local", &[], ""));
        assert_eq!(desktop.device_id(), b"local");
        assert_eq!(desktop.server_id, None);
        assert_eq!(desktop.config.unwrap().medium(), 32);
        assert_eq!(
            decode(desktop_introduction(b"local", b"group", "")).server_id(),
            b"group"
        );
        assert_eq!(
            decode(introduction(b"local", &[], "", UpgradeMedium::P2p)).server_id,
            Some(vec![])
        );
    }

    #[test]
    fn desktop_group_hints_are_optional_without_relaxing_file_transfer() {
        for mac in [
            None,
            Some(""),
            Some("020000000001"),
            Some("02-00-00-00-00-01"),
        ] {
            let mut frame = group_offer();
            let a = frame.server_available.as_mut().unwrap();
            a.server_id = None;
            let wifi = a.config.as_mut().unwrap().wifi.as_mut().unwrap();
            wifi.server_mac = mac.map(str::to_owned);
            wifi.client_ip = Some("not-a-static-address".into());
            let wire = frame.encode_to_vec();
            let offer = phone_go_offer(&wire).unwrap();
            assert!(offer.server_id.is_empty());
            assert!(offer.wifi.client_ip.is_none());
            assert!(UpgradeOffer::decode(&wire).is_err());
        }
        let mut frame = group_offer();
        let wifi = frame
            .server_available
            .as_mut()
            .unwrap()
            .config
            .as_mut()
            .unwrap()
            .wifi
            .as_mut()
            .unwrap();
        wifi.server_mac = None;
        let wire = frame.encode_to_vec();
        assert!(UpgradeOffer::decode(&wire).is_err());
        assert!(phone_go_offer(&wire).is_ok());
    }

    #[test]
    fn group_errors_are_specific_before_any_network_operation() {
        use DirectRejection::*;
        for (case, expected) in [
            WifiConfig,
            WifiAware,
            MissingEndpoint,
            EndpointAddress,
            EndpointAddress,
            EndpointPort,
            EndpointPort,
            GroupName,
            GroupSecurity,
            ServerAddress,
            ServerAddress,
            ServerAddress,
            GroupSecurity,
        ]
        .into_iter()
        .enumerate()
        {
            let mut frame = group_offer();
            let config = frame
                .server_available
                .as_mut()
                .unwrap()
                .config
                .as_mut()
                .unwrap();
            let wifi = config.wifi.as_mut().unwrap();
            match case {
                0 => config.wifi = None,
                1 => config.wifi_aware = Some(Vec::new()),
                2 => wifi.kcp = None,
                3 => wifi.kcp.as_mut().unwrap().ip = None,
                4 => wifi.kcp.as_mut().unwrap().ip = Some(Ipv4Addr::LOCALHOST.to_string()),
                5 => wifi.kcp.as_mut().unwrap().port = Some(0),
                6 => wifi.kcp.as_mut().unwrap().port = Some(65536),
                7 => wifi.ssid = Some("home".into()),
                8 => wifi.password = None,
                9 => wifi.server_mac = Some("00-00-00-00-00-00".into()),
                10 => wifi.server_mac = Some("01-00-00-00-00-01".into()),
                11 => wifi.server_mac = Some("02-00:00-00-00-01".into()),
                _ => wifi.password = Some("x".repeat(64)),
            }
            assert_eq!(phone_go_offer(&frame.encode_to_vec()).err(), Some(expected));
        }
        let mut frame = group_offer();
        let wifi = frame
            .server_available
            .as_mut()
            .unwrap()
            .config
            .as_mut()
            .unwrap()
            .wifi
            .as_mut()
            .unwrap();
        wifi.password = Some("a".repeat(64));
        assert!(phone_go_offer(&frame.encode_to_vec()).is_ok());
    }

    #[test]
    fn desktop_offer_does_not_accept_lan_or_conflicting_roles() {
        let mut frame = group_offer();
        let result = |msg: &pb::LinkUpgradeFrame| {
            phone_go_offer(&msg.encode_to_vec()).map(|offer| offer.role_pair)
        };
        assert_eq!(result(&frame), Ok(Some(GC_GO as u32)));
        let mut ambiguous = frame.clone();
        let entries = &mut ambiguous
            .server_available
            .as_mut()
            .unwrap()
            .roles
            .as_mut()
            .unwrap()
            .entries;
        entries.push(entries[0]);
        assert_eq!(result(&ambiguous), Err(DirectRejection::SelectedRole));
        let mut missing = frame.clone();
        missing.server_available.as_mut().unwrap().server_id = None;
        assert_eq!(result(&missing), Ok(Some(1)));
        frame.server_available.as_mut().unwrap().roles = Some(gc_only_role_frame());
        assert_eq!(result(&frame), Err(DirectRejection::SelectedRole));
        frame.server_available.as_mut().unwrap().roles = None;
        assert_eq!(result(&frame), Ok(None));
        frame
            .server_available
            .as_mut()
            .unwrap()
            .config
            .as_mut()
            .unwrap()
            .lan_kcp = Some(Default::default());
        assert!(phone_go_offer(&frame.encode_to_vec()).is_err());
    }
}
