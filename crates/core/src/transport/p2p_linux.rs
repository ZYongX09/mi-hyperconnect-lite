//! Linux MiShare GC: a phone GO is a temporary WPA2 infrastructure network.
//! NetworkManager owns the volatile profile for the lifetime of a dedicated bus connection.
use super::{DEFAULT_P2P_JOIN_TIMEOUT, P2P_ACTIVE_COUNT, P2pBusyGuard, WlanAdapterInfo};
use crate::{
    Result, WifiCapabilities,
    features::desktop::Outcome,
    protocol::messages::upgrade::{self, UpgradeOffer, WifiInfo},
    session::{LinkKind, Session, SessionEvent, UpgradePhysicalParams, incoming_cast::Direct},
    transport::{lan::PhysicalIo, link::MEDIUM_P2P, net_bypass},
};
use anyhow::{Context, bail, ensure};
use std::{collections::HashMap, net::Ipv4Addr, sync::atomic::Ordering, time::Duration};
use tokio::{
    sync::broadcast,
    time::{sleep, timeout},
};
use zbus::{
    Connection, ObjectPath, OwnedObjectPath, OwnedVariant, Proxy, Variant,
    proxy::{Builder, CacheProperties},
};

const NM: &str = "org.freedesktop.NetworkManager";
const MANAGER: &str = "/org/freedesktop/NetworkManager";
const DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const WIRELESS: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const AP: &str = "org.freedesktop.NetworkManager.AccessPoint";
const DISCONNECTED: u32 = 30;
const ACTIVATED: u32 = 100;
const INFRASTRUCTURE: u32 = 2;
const CAP_RSN: u32 = 0x20;
const CAP_5GHZ: u32 = 0x400;
const RSN_PSK: u32 = 0x100;
const POLL: Duration = Duration::from_millis(200);

type Properties<'a> = HashMap<&'static str, Variant<'a>>;
type Settings<'a> = HashMap<&'static str, Properties<'a>>;

async fn proxy<'a>(
    bus: &Connection,
    path: &'a str,
    interface: &'static str,
) -> zbus::Result<Proxy<'a>> {
    Builder::new(bus)
        .destination(NM)
        .path(path)
        .interface(interface)
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

async fn system_bus() -> zbus::Result<Connection> {
    zbus::connection::Builder::system()
        .method_timeout(Duration::from_secs(2))
        .build()
        .await
}

fn capabilities(flags: u32, active_frequency: u32) -> Option<WifiCapabilities> {
    if flags & CAP_RSN == 0 {
        return None;
    }
    // Some drivers omit frequency flags. Do not infer 5 GHz merely from WPA2 support.
    let mut flags_out = WifiCapabilities::SUPPORT_P2P | WifiCapabilities::SUPPORT_GC;
    if flags & CAP_5GHZ != 0 || (4900..5925).contains(&active_frequency) {
        flags_out |= WifiCapabilities::SUPPORT_BAND_5G;
    }
    Some(WifiCapabilities { flags: flags_out })
}

pub(crate) fn valid_mac(mac: &str) -> bool {
    let Ok(bytes) = hex::decode(mac.replace(':', "")) else {
        return false;
    };
    mac.len() == 17
        && mac.split(':').all(|part| part.len() == 2)
        && bytes.len() == 6
        && bytes[0] & 1 == 0
        && bytes != [0; 6]
}

async fn adapter(bus: &Connection, path: &str) -> Result<(WlanAdapterInfo, bool)> {
    let dev = proxy(bus, path, DEVICE).await?;
    ensure!(
        dev.get_property::<u32>("DeviceType").await? == 2
            && dev.get_property::<bool>("Managed").await?,
        "not a managed Wi-Fi adapter"
    );
    let state = dev.get_property::<u32>("State").await?;
    ensure!(matches!(state, DISCONNECTED | ACTIVATED), "Wi-Fi not ready");
    let wifi = proxy(bus, path, WIRELESS).await?;
    let connected = state == ACTIVATED;
    ensure!(
        !connected || wifi.get_property::<u32>("Mode").await? == INFRASTRUCTURE,
        "Wi-Fi is not in station mode"
    );
    let mac: String = wifi.get_property("HwAddress").await?;
    ensure!(valid_mac(&mac), "invalid Wi-Fi address");
    let flags = wifi.get_property("WirelessCapabilities").await?;
    let mut frequency = 0;
    if connected
        && let Ok(ap) = wifi
            .get_property::<OwnedObjectPath>("ActiveAccessPoint")
            .await
        && ap.as_str() != "/"
    {
        frequency = proxy(bus, ap.as_str(), AP)
            .await?
            .get_property("Frequency")
            .await
            .unwrap_or(0);
    }
    Ok((
        WlanAdapterInfo {
            interface_name: dev.get_property("Interface").await?,
            mac_address: mac.to_ascii_lowercase(),
            connected_ssid: None,
            capabilities: capabilities(flags, frequency).context("Wi-Fi lacks WPA2")?,
        },
        connected,
    ))
}

async fn find_adapter() -> Result<Option<WlanAdapterInfo>> {
    let bus = system_bus().await?;
    let nm = proxy(&bus, MANAGER, NM).await?;
    if !nm.get_property::<bool>("WirelessEnabled").await? {
        return Ok(None);
    }
    let permissions: HashMap<String, String> = nm.call("GetPermissions", &()).await?;
    if [
        "org.freedesktop.NetworkManager.network-control",
        "org.freedesktop.NetworkManager.settings.modify.system",
    ]
    .iter()
    .any(|key| permissions.get(*key).is_none_or(|p| p != "yes"))
    {
        tracing::debug!(
            "[p2p] NetworkManager cannot activate a temporary Wi-Fi connection without prompting"
        );
        return Ok(None);
    }
    let devices: Vec<OwnedObjectPath> = nm.call("GetDevices", &()).await?;
    let mut fallback = None;
    for path in devices {
        if let Ok((info, connected)) = adapter(&bus, path.as_str()).await {
            if connected {
                return Ok(Some(info));
            }
            fallback = Some(info);
        }
    }
    Ok(fallback)
}

pub async fn detect_wlan() -> Option<WlanAdapterInfo> {
    timeout(Duration::from_secs(2), find_adapter())
        .await
        .ok()?
        .ok()
        .flatten()
}

/// Network identity for short-lived reconnect hints. Never guess from a subnet or SSID alone.
pub async fn lan_profile(local: Ipv4Addr, peer: Ipv4Addr) -> Option<String> {
    if !local.is_private() || !peer.is_private() || peer.octets()[..3] == [192, 168, 49] {
        return None;
    }
    let interfaces = if_addrs::get_if_addrs().ok()?;
    if interfaces.iter().any(|addr| addr.ip() == peer) {
        return None;
    }
    let mut routes = interfaces.iter().filter(|addr| addr.ip() == local);
    let route = routes.next()?;
    let if_addrs::IfAddr::V4(v4) = &route.addr else {
        return None;
    };
    if routes.next().is_some()
        || !on_link(local, v4.netmask, peer)
        || !crate::discovery::interfaces()
            .ok()?
            .iter()
            .any(|i| i.name == route.name && i.address == local)
    {
        return None;
    }
    timeout(Duration::from_millis(750), async {
        let bus = system_bus().await.ok()?;
        let nm = proxy(&bus, MANAGER, NM).await.ok()?;
        let device: OwnedObjectPath = nm
            .call("GetDeviceByIpIface", &(route.name.as_str(),))
            .await
            .ok()?;
        let dev = proxy(&bus, device.as_str(), DEVICE).await.ok()?;
        if dev.get_property::<u32>("State").await.ok()? != ACTIVATED {
            return None;
        }
        let active: OwnedObjectPath = dev.get_property("ActiveConnection").await.ok()?;
        let id: String = proxy(&bus, active.as_str(), ACTIVE)
            .await
            .ok()?
            .get_property("Uuid")
            .await
            .ok()?;
        uuid::Uuid::parse_str(&id).ok()?;
        Some(id)
    })
    .await
    .ok()
    .flatten()
}

// Volatile connections bound to the bus client disappear on exit. Never delete profiles by name.
pub fn cleanup_stale_p2p_state() {}

fn validate_offer(wifi: &WifiInfo) -> Result<()> {
    ensure!(
        wifi.ssid.starts_with("DIRECT-")
            && wifi.ssid.len() <= 32
            && !wifi.ssid.chars().any(char::is_control),
        "invalid phone GO SSID"
    );
    ensure!(
        (8..=63).contains(&wifi.password.len()) && !wifi.password.chars().any(char::is_control),
        "invalid WPA2 passphrase"
    );
    ensure!(
        wifi.kcp_ip.is_private() && wifi.kcp_port != 0,
        "invalid phone GO endpoint"
    );
    Ok(())
}

fn profile<'a>(iface: &'a str, wifi: &'a WifiInfo) -> Settings<'a> {
    HashMap::from([
        (
            "connection",
            HashMap::from([
                ("id", Variant::from("MiHyperConnect temporary Wi-Fi")),
                ("type", Variant::from("802-11-wireless")),
                ("interface-name", Variant::from(iface)),
                ("autoconnect", Variant::from(false)),
            ]),
        ),
        (
            "802-11-wireless",
            HashMap::from([
                ("ssid", Variant::from(wifi.ssid.as_bytes())),
                ("mode", Variant::from("infrastructure")),
                // The legacy D-Bus property `cloned-mac-address` accepts only a byte array.
                ("assigned-mac-address", Variant::from("preserve")),
            ]),
        ),
        (
            "802-11-wireless-security",
            HashMap::from([
                ("key-mgmt", Variant::from("wpa-psk")),
                ("psk", Variant::from(wifi.password.as_str())),
            ]),
        ),
        (
            "ipv4",
            HashMap::from([
                ("method", Variant::from("auto")),
                ("never-default", Variant::from(true)),
                ("ignore-auto-dns", Variant::from(true)),
                ("ignore-auto-routes", Variant::from(true)),
                ("may-fail", Variant::from(false)),
            ]),
        ),
        (
            "ipv6",
            HashMap::from([("method", Variant::from("disabled"))]),
        ),
    ])
}

fn activation_options() -> Properties<'static> {
    HashMap::from([
        ("persist", Variant::from("volatile")),
        ("bind-activation", Variant::from("dbus-client")),
    ])
}

async fn refresh_wifi(wireless: &Proxy<'_>) -> zbus::Result<()> {
    // NetworkManager's iwd backend rejects the `ssids` option. The phone GO broadcasts
    // its SSID, so an ordinary scan works on both iwd and wpa_supplicant.
    wireless.call("RequestScan", &(Properties::new(),)).await
}

async fn matches_go(ap: &Proxy<'_>, ssid: &[u8]) -> bool {
    ap.get_property::<Vec<u8>>("Ssid")
        .await
        .is_ok_and(|s| s == ssid)
        && ap
            .get_property::<u32>("RsnFlags")
            .await
            .is_ok_and(|f| f & RSN_PSK != 0)
}

async fn group_candidate(
    bus: &Connection,
    wireless: &Proxy<'_>,
    ssid: &[u8],
    unique: bool,
) -> Result<Option<OwnedObjectPath>> {
    let aps: Vec<OwnedObjectPath> = wireless.call("GetAllAccessPoints", &()).await?;
    let mut candidate = None;
    for path in aps {
        let ap = proxy(bus, path.as_str(), AP).await?;
        if matches_go(&ap, ssid).await {
            if !unique {
                return Ok(Some(path));
            }
            ensure!(candidate.is_none(), "ambiguous desktop group");
            candidate = Some(path);
        }
    }
    Ok(candidate)
}

async fn find_go(
    bus: &Connection,
    path: &str,
    ssid: &[u8],
    desktop: bool,
) -> Result<OwnedObjectPath> {
    let wireless = proxy(bus, path, WIRELESS).await?;
    let mut next_scan = tokio::time::Instant::now();
    let mut refresh = if desktop {
        Some(join::Scan::new(wireless.get_property("LastScan").await?))
    } else {
        None
    };
    loop {
        // The offer can arrive before the first beacon. A busy scanner may also
        // reject RequestScan while still updating the cache, so keep polling it.
        let now = tokio::time::Instant::now();
        if now >= next_scan && refresh.as_ref().is_none_or(|scan| !scan.settling()) {
            if refresh_wifi(&wireless).await.is_err() {
                tracing::debug!("[p2p] Wi-Fi refresh unavailable; checking NetworkManager cache");
            }
            next_scan = now + Duration::from_secs(3);
        }
        let candidate = group_candidate(bus, &wireless, ssid, desktop).await?;
        let ready = if let Some(scan) = &mut refresh {
            let last = wireless.get_property("LastScan").await?;
            scan.observe(last, candidate, tokio::time::Instant::now())
        } else {
            candidate
        };
        if let Some(path) = ready {
            return Ok(path);
        }
        sleep(Duration::from_millis(400)).await;
    }
}

fn on_link(ip: Ipv4Addr, mask: Ipv4Addr, peer: Ipv4Addr) -> bool {
    let host = u32::from(peer) & !u32::from(mask);
    ip != peer
        && crate::discovery::same_ipv4_subnet(ip, mask, peer)
        && host != 0
        && host != !u32::from(mask)
}

fn local_address(iface: &str, peer: Ipv4Addr) -> Result<Option<Ipv4Addr>> {
    Ok(if_addrs::get_if_addrs()?.into_iter().find_map(|addr| {
        if addr.name == iface
            && let if_addrs::IfAddr::V4(v4) = addr.addr
            && on_link(v4.ip, v4.netmask, peer)
        {
            Some(v4.ip)
        } else {
            None
        }
    }))
}

struct Lease {
    bus: Connection,
    device: OwnedObjectPath,
    previous: Option<OwnedObjectPath>,
    active: OwnedObjectPath,
    displaced_lan: bool,
}

impl Lease {
    async fn wait_for_ip(&self, iface: &str, peer: Ipv4Addr) -> Result<Ipv4Addr> {
        let active = proxy(&self.bus, self.active.as_str(), ACTIVE).await?;
        loop {
            match active.get_property::<u32>("State").await? {
                0 | 1 => (),
                2 => {
                    if let Some(local) = local_address(iface, peer)? {
                        return Ok(local);
                    }
                }
                _ => bail!("phone GO activation failed"),
            }
            sleep(POLL).await;
        }
    }

    async fn restore(&self) -> Result<()> {
        let dev = proxy(&self.bus, self.device.as_str(), DEVICE).await?;
        let current = dev
            .get_property::<OwnedObjectPath>("ActiveConnection")
            .await?;
        if current != self.active && current.as_str() != "/" {
            // The user (or NetworkManager) already selected a different connection.
            return Ok(());
        }
        let nm = proxy(&self.bus, MANAGER, NM).await?;
        if let Some(previous) = &self.previous {
            let restored: OwnedObjectPath = nm
                .call(
                    "ActivateConnection",
                    &(previous, &self.device, ObjectPath::from_static_str("/")?),
                )
                .await?;
            // ActivateConnection returns before DHCP. Keep discovery from tearing down
            // the LAN carrier until the previous profile is usable again.
            let active = proxy(&self.bus, restored.as_str(), ACTIVE).await?;
            loop {
                match active.get_property::<u32>("State").await? {
                    0 | 1 => sleep(POLL).await,
                    2 => break,
                    _ => bail!("previous Wi-Fi activation failed"),
                }
            }
        } else if current == self.active {
            let _: () = nm.call("DeactivateConnection", &(&self.active,)).await?;
        }
        Ok(())
    }
}

enum Channel {
    Files { full: u32, local: u8, remote: u8 },
    Cast(Direct),
}

impl Channel {
    async fn pending(&self, session: &Session) -> bool {
        match self {
            Self::Files {
                full,
                local,
                remote,
            } => {
                session
                    .pending_mishare_upgrade(*full, *local, *remote)
                    .await
            }
            Self::Cast(direct) => direct.pending(session, false).await,
        }
    }

    async fn permitted(&self, session: &Session) -> bool {
        (matches!(self, Self::Cast(_)) || session.prefer_p2p_upgrade())
            && self.pending(session).await
    }

    fn claim_radio() -> Result<P2pBusyGuard> {
        P2P_ACTIVE_COUNT
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| P2pBusyGuard)
            .map_err(|_| anyhow::anyhow!("another direct transfer is active"))
    }
}

struct Activation {
    bus: Connection,
    device: OwnedObjectPath,
    original: OwnedObjectPath,
    previous: Option<OwnedObjectPath>,
    displaced_lan: bool,
    ap: OwnedObjectPath,
}

async fn prepare_activation(
    session: &Session,
    channel: &Channel,
    iface: &str,
    mac: &str,
    wifi: &WifiInfo,
) -> Result<Activation> {
    let bus = system_bus().await?;
    let nm = proxy(&bus, MANAGER, NM).await?;
    let device: OwnedObjectPath = nm.call("GetDeviceByIpIface", &(iface,)).await?;
    let dev = proxy(&bus, device.as_str(), DEVICE).await?;
    let current: OwnedObjectPath = dev.get_property("ActiveConnection").await?;
    if matches!(channel, Channel::Cast(_)) {
        ensure!(
            channel.permitted(session).await,
            "CAST cancelled before scan"
        );
    }
    let ap = timeout(
        Duration::from_secs(6),
        find_go(
            &bus,
            device.as_str(),
            wifi.ssid.as_bytes(),
            matches!(channel, Channel::Cast(_)),
        ),
    )
    .await
    .context("phone GO not visible")??;
    let (adapter, connected) = adapter(&bus, device.as_str()).await?;
    ensure!(
        adapter.mac_address == mac
            && dev
                .get_property::<OwnedObjectPath>("ActiveConnection")
                .await?
                == current,
        "Wi-Fi connection changed during scan"
    );
    let previous = if connected {
        Some(
            proxy(&bus, current.as_str(), ACTIVE)
                .await?
                .get_property("Connection")
                .await?,
        )
    } else {
        ensure!(
            current.as_str() == "/",
            "another connection is being activated"
        );
        None
    };
    ensure!(
        channel.permitted(session).await
            && session.link_kind() == Some(LinkKind::Lan)
            && !crate::discovery::is_peer_default_gateway(session.local_ip(), session.peer_ip()),
        "upgrade no longer requested"
    );
    // After activation the original address is gone, so identify its owner now.
    let displaced_lan = connected
        && if_addrs::get_if_addrs()?
            .iter()
            .any(|addr| addr.name == iface && addr.ip() == session.local_ip());
    Ok(Activation {
        bus,
        device,
        original: current,
        previous,
        displaced_lan,
        ap,
    })
}

impl Activation {
    async fn start(self, iface: &str, wifi: &WifiInfo) -> Result<Lease> {
        let Self {
            bus,
            device,
            previous,
            displaced_lan,
            ap,
            ..
        } = self;
        let nm = proxy(&bus, MANAGER, NM).await?;
        let (_, active, _): (
            OwnedObjectPath,
            OwnedObjectPath,
            HashMap<String, OwnedVariant>,
        ) = nm
            .call(
                "AddAndActivateConnection2",
                &(profile(iface, wifi), &device, ap, activation_options()),
            )
            .await
            .map_err(|_| {
                anyhow::anyhow!("NetworkManager rejected the temporary Wi-Fi connection")
            })?;
        Ok(Lease {
            bus,
            device,
            previous,
            active,
            displaced_lan,
        })
    }
}

async fn attach(
    session: &Session,
    channel: &Channel,
    offer: &UpgradeOffer,
    mac: &str,
    local: Ipv4Addr,
    displaced_lan: bool,
) -> Result<()> {
    ensure!(channel.permitted(session).await, "upgrade cancelled");
    let (full, cast) = match channel {
        Channel::Files { full, .. } => (*full, None),
        Channel::Cast(direct) => (direct.full, Some(direct.clone())),
    };
    let socket = net_bypass::bind_udp_to_local(local).await?;
    let tunnel_port = Some(socket.local_addr()?.port());
    let peer = offer.wifi.kcp_ip;
    let device = session.account().short_id();
    let introduction = if cast.is_some() {
        upgrade::desktop_introduction(device.as_bytes(), &offer.server_id, mac)
    } else {
        upgrade::introduction(device.as_bytes(), &offer.server_id, mac, offer.medium)
    };
    session
        .upgrade_physical(UpgradePhysicalParams {
            io: PhysicalIo {
                socket: socket.into(),
                peer: (peer, offer.wifi.kcp_port).into(),
                incoming: None,
            },
            medium: MEDIUM_P2P,
            full,
            cast,
            introduction,
            tunnel_port,
            local,
            peer,
            timeout: Duration::from_secs(5),
            displaced_lan,
        })
        .await
}

async fn handle_offer(
    session: &Session,
    channel: &Channel,
    iface: &str,
    mac: &str,
    offer: UpgradeOffer,
) -> Result<()> {
    validate_offer(&offer.wifi)?;
    ensure!(
        session.prefer_p2p_upgrade() && session.link_kind() == Some(LinkKind::Lan),
        "LAN preferred"
    );
    let _busy = Channel::claim_radio()?;
    let deadline = tokio::time::Instant::now() + DEFAULT_P2P_JOIN_TIMEOUT;
    let prepared = tokio::time::timeout_at(
        deadline,
        prepare_activation(session, channel, iface, mac, &offer.wifi),
    )
    .await??;
    let lease = prepared.start(iface, &offer.wifi).await?;
    let result: Result<()> = async {
        let ip = tokio::time::timeout_at(deadline, lease.wait_for_ip(iface, offer.wifi.kcp_ip))
            .await??;
        attach(session, channel, &offer, mac, ip, lease.displaced_lan).await?;
        tracing::info!("[p2p] Linux secondary link active");
        while !session.is_closed() && session.link_kind() == Some(LinkKind::Direct) {
            sleep(POLL).await;
        }
        Ok(())
    }
    .await;
    if !matches!(
        timeout(Duration::from_secs(12), lease.restore()).await,
        Ok(Ok(()))
    ) {
        tracing::warn!("[p2p] could not restore previous Wi-Fi; check NetworkManager");
    }
    result
}

#[path = "p2p_linux_cast.rs"]
mod cast;
#[path = "p2p_linux_join.rs"]
mod join;
pub(crate) use cast::{CastLink, CastRoute};

#[cfg(test)]
#[path = "p2p_linux_tests.rs"]
mod tests;

pub fn spawn_inbound_p2p_handler(
    session: Session,
    iface: String,
    mac: String,
) -> tokio::task::JoinHandle<()> {
    let mut events = session.events();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(SessionEvent::LinkUpgrade {
                    full,
                    local,
                    remote,
                    outgoing: false,
                    frame,
                }) => {
                    let channel = Channel::Files {
                        full,
                        local,
                        remote,
                    };
                    if !channel.pending(&session).await {
                        continue;
                    }
                    let result = match UpgradeOffer::decode(&frame) {
                        Ok(Some(offer)) if offer.medium.is_p2p() => {
                            handle_offer(&session, &channel, &iface, &mac, offer).await
                        }
                        Ok(_) => continue,
                        Err(_) => Err(anyhow::anyhow!("invalid upgrade offer")),
                    };
                    if let Err(err) = result {
                        tracing::warn!(
                            "[p2p] Linux Wi-Fi upgrade failed: {err}; attempting LAN fallback"
                        );
                        if channel.pending(&session).await {
                            let _ = session.cancel_link_upgrade(full).await;
                        }
                    }
                }
                Ok(SessionEvent::Disconnected(_)) | Err(broadcast::error::RecvError::Closed) => {
                    break;
                }
                Err(broadcast::error::RecvError::Lagged(_)) if session.is_closed() => break,
                _ => (),
            }
        }
    })
}
