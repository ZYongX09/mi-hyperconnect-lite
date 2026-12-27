//! Short-lived Linux supplement to the shared port 5353 browser.
use super::{
    DeviceEndpoint, MdnsEvent, SERVICE, WatcherLimiter, is_active_self_instance,
    is_interface_usable_in, is_physical_interface_in, is_usable_lan_ipv4, parse_app_data,
    raw_ipv4_interfaces, same_ipv4_subnet,
};
use simple_dns::{CLASS, Name, OPCODE, Packet, PacketFlag, Question, RCODE, TYPE, rdata::RData};
use socket2::SockRef;
use std::{
    collections::BTreeSet,
    io,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::{net::UdpSocket, sync::mpsc, task::JoinSet, time::timeout};

const DESTINATION: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);
const MAX_BYTES: usize = 8972;
const MAX_PACKETS: usize = 32;
const WINDOW: Duration = Duration::from_millis(1350);

struct Link {
    local: Ipv4Addr,
    mask: Ipv4Addr,
    own: Vec<Ipv4Addr>,
}

impl Link {
    fn accepts(&self, source: SocketAddrV4) -> bool {
        let peer = *source.ip();
        let hosts = !u32::from(self.mask);
        let host = u32::from(peer) & hosts;
        source.port() == DESTINATION.port()
            && peer.is_private()
            && is_usable_lan_ipv4(peer)
            && !self.own.contains(&peer)
            && hosts.trailing_ones() == hosts.count_ones()
            && host != 0
            && host != hosts
            && same_ipv4_subnet(self.local, self.mask, peer)
    }
}

fn open(local: Ipv4Addr) -> Option<(Link, UdpSocket)> {
    if !local.is_private() || !is_usable_lan_ipv4(local) {
        return None;
    }
    let raw = raw_ipv4_interfaces().ok()?;
    let mut matches = raw.iter().filter(|(_, ip, _)| *ip == local);
    let (name, _, mask) = matches.next()?;
    let root = Path::new("/sys/class/net");
    if matches.next().is_some()
        || !is_physical_interface_in(name, root)
        || !is_interface_usable_in(name, root)
    {
        return None;
    }
    let link = Link {
        local,
        mask: *mask,
        own: raw.iter().map(|(_, ip, _)| *ip).collect(),
    };
    let socket = bound_socket(name, local)
        .inspect_err(|e| tracing::debug!("mDNS supplemental socket unavailable: {}", e.kind()))
        .ok()?;
    Some((link, socket))
}

fn bound_socket(name: &str, local: Ipv4Addr) -> io::Result<UdpSocket> {
    let udp = std::net::UdpSocket::bind((local, 0))?;
    let socket = SockRef::from(&udp);
    socket.bind_device(Some(name.as_bytes()))?;
    socket.set_multicast_if_v4(&local)?;
    udp.set_multicast_ttl_v4(255)?;
    udp.set_multicast_loop_v4(false)?;
    udp.set_nonblocking(true)?;
    UdpSocket::from_std(udp)
}

fn query() -> simple_dns::Result<Vec<u8>> {
    let mut packet = Packet::new_query(0);
    packet.questions.push(Question::new(
        Name::new(SERVICE)?,
        TYPE::PTR.into(),
        CLASS::IN.into(),
        true,
    ));
    packet.build_bytes_vec()
}

// Only a single self-contained service can be attributed to the reply source.
// Leave proxies, multi-instance answers and cross-packet resolution to mdns-sd.
fn reply(data: &[u8], local: Ipv4Addr, peer: Ipv4Addr) -> Option<DeviceEndpoint> {
    if data.len() > MAX_BYTES
        || data
            .get(4..12)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&count| usize::from(u16::from_be_bytes(count)))
            .sum::<usize>()
            > 64
    {
        return None;
    }
    let packet = Packet::parse(data).ok()?;
    let service = Name::new(SERVICE).ok()?;
    if packet.id() != 0
        || !packet.has_flags(PacketFlag::RESPONSE)
        || packet.has_flags(PacketFlag::TRUNCATION)
        || packet.opcode() != OPCODE::StandardQuery
        || packet.rcode() != RCODE::NoError
        || !packet.name_servers.is_empty()
        || packet.questions.len() > 1
        || packet.questions.iter().any(|q| {
            q.qname != service || q.qtype != TYPE::PTR.into() || q.qclass != CLASS::IN.into()
        })
    {
        return None;
    }
    let mut ptr = None;
    let mut srv = None;
    let mut txt = None;
    let mut addr = None;
    for rr in packet.answers.iter().chain(&packet.additional_records) {
        if rr.class != CLASS::IN || rr.ttl == 0 {
            return None;
        }
        match &rr.rdata {
            RData::PTR(target) if rr.name == service && ptr.is_none() => ptr = Some(&target.0),
            RData::SRV(s) if srv.is_none() && s.port != 0 && !s.target.get_labels().is_empty() => {
                srv = Some((&rr.name, &s.target))
            }
            RData::TXT(t) if txt.is_none() => txt = Some((&rr.name, t)),
            RData::A(a) if addr.is_none() && a.address == u32::from(peer) => addr = Some(&rr.name),
            RData::AAAA(_) | RData::NSEC(_) => {}
            _ => return None,
        }
    }
    let instance = ptr?;
    let (owner, host) = srv?;
    let (txt_owner, txt) = txt?;
    if !instance.is_subdomain_of(&service)
        || instance.get_labels().len() != service.get_labels().len() + 1
        || owner != instance
        || txt_owner != instance
        || addr.is_some_and(|a| a != host)
    {
        return None;
    }
    let label = std::str::from_utf8(instance.as_bytes().next()?).ok()?;
    if label.is_empty() || label.contains(['.', '\\']) || label.chars().any(char::is_control) {
        return None;
    }
    let instance = format!("{}.{SERVICE}", label.to_lowercase());
    if is_active_self_instance(&instance) {
        return None;
    }
    let mut encoded = Vec::new();
    for (key, value) in txt.iter_raw() {
        if key.eq_ignore_ascii_case(b"AppData") {
            let fragment = value?;
            if fragment.is_empty() || encoded.len() + fragment.len() > 2048 {
                return None;
            }
            encoded.extend_from_slice(fragment);
        }
    }
    let app = parse_app_data(&encoded)?;
    if app.name.chars().any(char::is_control) || crate::config::is_pc_device_type(app.device_type) {
        return None;
    }
    tracing::debug!(
        source_fallback = addr.is_none(),
        "mDNS unicast service resolved"
    );
    Some(DeviceEndpoint {
        local_ip: local,
        ip: peer,
        port: app.port,
        name: app.name,
        device_type: app.device_type,
        instance,
    })
}

async fn exchange(
    socket: &UdpSocket,
    link: &Link,
    mut accept: impl FnMut(DeviceEndpoint),
) -> io::Result<()> {
    let query = query().map_err(io::Error::other)?;
    socket.send_to(&query, DESTINATION).await?;
    let mut seen = BTreeSet::new();
    let mut buf = vec![0; MAX_BYTES + 1];
    for _ in 0..MAX_PACKETS {
        let (len, source) = socket.recv_from(&mut buf).await?;
        if let SocketAddr::V4(from) = source
            && link.accepts(from)
            && !seen.contains(from.ip())
            && let Some(ep) = reply(&buf[..len], link.local, *from.ip())
        {
            seen.insert(ep.ip);
            accept(ep);
        }
    }
    Ok(())
}

async fn probe(local: Ipv4Addr, accept: impl FnMut(DeviceEndpoint)) {
    if crate::transport::p2p_win::is_p2p_busy() {
        return;
    }
    let Some((link, socket)) = open(local) else {
        return;
    };
    if let Ok(Err(e)) = timeout(WINDOW, exchange(&socket, &link, accept)).await {
        tracing::debug!("mDNS supplemental query unavailable: {}", e.kind());
    }
}

pub(super) fn one_shot(local: Ipv4Addr) -> (JoinSet<()>, mpsc::Receiver<DeviceEndpoint>) {
    let (tx, rx) = mpsc::channel(MAX_PACKETS);
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        probe(local, |ep| {
            let _ = tx.try_send(ep);
        })
        .await;
    });
    (tasks, rx)
}

#[derive(Default)]
pub(super) struct Probes {
    tasks: JoinSet<()>,
    next: Option<Instant>,
    started: Option<Instant>,
    last_check: Option<SystemTime>,
}

impl Probes {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn due(&mut self, now: Instant, wall: SystemTime, refresh: bool) -> bool {
        // CLOCK_MONOTONIC pauses during Linux suspend. A resume may keep the same IP.
        let resumed = self
            .last_check
            .replace(wall)
            .and_then(|last| wall.duration_since(last).ok())
            .is_some_and(|gap| gap >= Duration::from_secs(12));
        if refresh || resumed || self.started.is_none() {
            self.started = Some(now);
        } else if self.next.is_some_and(|at| now < at) {
            return false;
        }
        let elapsed = now.duration_since(self.started.unwrap_or(now));
        let seconds = match elapsed.as_secs() {
            0..20 => 3,
            20..50 => 9,
            _ => 60,
        };
        self.next = Some(now + Duration::from_secs(seconds));
        true
    }

    pub(super) fn poll(
        &mut self,
        ips: &[Ipv4Addr],
        tx: &mpsc::Sender<MdnsEvent>,
        limiter: &Arc<Mutex<WatcherLimiter>>,
        refresh: bool,
    ) {
        while self.tasks.try_join_next().is_some() {}
        if ips.is_empty()
            || !self.due(Instant::now(), SystemTime::now(), refresh)
            || !self.tasks.is_empty()
            || tx.is_closed()
        {
            return;
        }
        for &local in ips {
            let tx = tx.clone();
            let limiter = limiter.clone();
            self.tasks.spawn(async move {
                probe(local, |ep| {
                    let Ok(slot) = tx.try_reserve() else { return };
                    if crate::common::lock_or_recover(&limiter, "discovery.limiter")
                        .allow_upsert(&ep, Instant::now())
                    {
                        slot.send(MdnsEvent::Upsert(ep));
                    }
                })
                .await;
            });
        }
    }
}

#[cfg(test)]
mod tests;
