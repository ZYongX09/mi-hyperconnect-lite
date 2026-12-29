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
        let frame = pb::LinkUpgradeFrame::decode(data)?;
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

fn phone_go_roles(roles: &pb::P2pRolePairs) -> bool {
    matches!(roles.entries.as_slice(), [pair]
        if roles.medium.is_none_or(|m| m == UpgradeMedium::P2p.value())
            && roles.role_pair_types.is_none_or(|mask| mask == 1)
            && pair.role_pair_type == Some(1)
            && pair.can_be_server.is_none_or(|v| v == 1)
            && pair.can_be_client() == 0)
}

/// The desktop receiver only joins a phone-hosted group, never a reverse or mixed offer.
pub fn phone_go_query(data: &[u8]) -> bool {
    let Ok(frame) = pb::LinkUpgradeFrame::decode(data) else {
        return false;
    };
    frame.upgrade_type() == UpgradeFrameKind::ServerQuery as u64
        && frame.server_available.is_none()
        && frame.client_introduction.is_none()
        && frame.client_introduction_ack.is_none()
        && frame.server_query.is_some_and(|q| {
            q.can_be_server() == 1
                && q.can_be_client() == 0
                && q.config
                    .is_some_and(|c| c.medium() == UpgradeMedium::P2p.value())
                && q.roles.as_ref().is_some_and(phone_go_roles)
        })
}

pub fn phone_go_offer(data: &[u8]) -> Result<UpgradeOffer> {
    let frame = pb::LinkUpgradeFrame::decode(data)?;
    ensure!(
        frame.upgrade_type() == UpgradeFrameKind::ServerAvailable as u64
            && frame.server_query.is_none()
            && frame.client_introduction.is_none()
            && frame.client_introduction_ack.is_none()
            && frame.server_available.is_some_and(|a| {
                !a.server_id().is_empty()
                    && a.roles.as_ref().is_none_or(phone_go_roles)
                    && a.config.is_some_and(|c| {
                        c.medium() == UpgradeMedium::P2p.value()
                            && c.lan_kcp.is_none()
                            && c.wifi.is_some()
                    })
            }),
        "incompatible phone Direct offer"
    );
    UpgradeOffer::decode(data)?.context("missing phone Direct offer")
}

fn client_config(address: &str, medium: UpgradeMedium) -> pb::ClientConfig {
    pb::ClientConfig {
        medium: Some(medium.value()),
        address: Some(address.to_owned()),
    }
}

/// One GC-only P2P role-pair entry (`can_be_client = 1`, `can_be_server = 0`)
/// so role negotiation selects `Phone = GO, PC = GC` in both directions.
fn gc_only_role_frame() -> pb::P2pRolePairs {
    pb::P2pRolePairs {
        medium: Some(0x20),
        role_pair_types: Some(1),
        entries: vec![pb::P2pRolePairInfo {
            role_pair_type: Some(1),
            can_be_server: None,
            can_be_client: Some(1),
            c_link_client_type: Some(0x20),
            c_link_server_type: Some(1),
            s_link_client_type: Some(0x20),
            s_link_server_type: Some(1),
        }],
    }
}

/// Build a GC-only `ServerQuery` (`can_be_server = false`, `can_be_client = true`).
pub fn query(address: &str, medium: UpgradeMedium) -> Vec<u8> {
    pb::LinkUpgradeFrame {
        upgrade_type: Some(UpgradeFrameKind::ServerQuery as u64),
        server_query: Some(pb::ServerQuery {
            config: Some(client_config(address, medium)),
            can_be_server: None,
            can_be_client: Some(1),
            flag4: medium.is_p2p().then_some(1),
            roles: medium.is_p2p().then(gc_only_role_frame),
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
    pb::LinkUpgradeFrame {
        upgrade_type: Some(UpgradeFrameKind::ClientIntroduction as u64),
        client_introduction: Some(pb::ClientIntroduction {
            device_id: Some(device_id.to_vec()),
            server_id: Some(server_id.to_vec()),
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

    fn phone_query() -> pb::LinkUpgradeFrame {
        let mut frame =
            pb::LinkUpgradeFrame::decode(query("", UpgradeMedium::P2p).as_slice()).unwrap();
        let q = frame.server_query.as_mut().unwrap();
        q.can_be_server = Some(1);
        q.can_be_client = Some(0);
        let role = &mut q.roles.as_mut().unwrap().entries[0];
        role.can_be_server = Some(1);
        role.can_be_client = Some(0);
        frame
    }

    #[test]
    fn desktop_query_requires_a_single_phone_server_role() {
        assert!(phone_go_query(&phone_query().encode_to_vec()));
        assert!(!phone_go_query(&query("", UpgradeMedium::P2p)));
        assert!(!phone_go_query(&[0xff]));
        for case in 0..8 {
            let mut frame = phone_query();
            let q = frame.server_query.as_mut().unwrap();
            let roles = q.roles.as_mut().unwrap();
            match case {
                0 => frame.upgrade_type = Some(1),
                1 => q.can_be_client = Some(1),
                2 => q.can_be_server = None,
                3 => q.config.as_mut().unwrap().medium = Some(128),
                4 => roles.entries.clear(),
                5 => roles.entries.push(roles.entries[0].clone()),
                6 => roles.entries[0].role_pair_type = Some(0x100000001),
                _ => frame.server_available = Some(Default::default()),
            }
            assert!(!phone_go_query(&frame.encode_to_vec()));
        }
    }

    #[test]
    fn desktop_offer_does_not_accept_lan_or_conflicting_roles() {
        let mut frame = pb::LinkUpgradeFrame {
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
        };
        assert!(phone_go_offer(&frame.encode_to_vec()).is_ok());
        frame.server_available.as_mut().unwrap().roles = Some(gc_only_role_frame());
        assert!(phone_go_offer(&frame.encode_to_vec()).is_err());
        frame.server_available.as_mut().unwrap().roles = None;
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
