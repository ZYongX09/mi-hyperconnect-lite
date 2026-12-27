//! Windows nearby discovery. BLE addresses select a transport, never a cached LAN session.
use super::*;
use mi_core::ble::{
    BleDevice, BleEvent, BleInboundConnection, BlePeripheral, BleWatcher, UUID_FCC0_16,
};

const DEVICE_TTL: Duration = Duration::from_secs(30);
const MAX_NEARBY: usize = 64;

pub(super) enum Event {
    Inbound(BleInboundConnection),
    Discovery(BleEvent),
}

#[derive(Default)]
pub(super) struct Nearby {
    devices: BTreeMap<String, (BleDevice, Instant)>,
    radio: Option<Radio>,
}

struct Radio {
    watcher: Option<Arc<BleWatcher>>,
    rx: Option<tmpsc::Receiver<BleEvent>>,
    peripheral: Option<BlePeripheral>,
    inbound: Option<tmpsc::Receiver<BleInboundConnection>>,
    restarting: Arc<AtomicBool>,
    last_cycle: Instant,
    last_start: Instant,
    foreground_until: Option<Instant>,
}

fn endpoint(dev: &BleDevice) -> DeviceEndpoint {
    DeviceEndpoint {
        local_ip: Ipv4Addr::UNSPECIFIED,
        ip: Ipv4Addr::UNSPECIFIED,
        port: 0,
        name: dev.name.clone(),
        device_type: u32::from(dev.advertisement.device_type),
        instance: format!("ble:{}", dev.address),
    }
}

impl Nearby {
    pub(super) fn is_active(&self) -> bool {
        self.radio.is_some()
    }

    pub(super) fn start(&mut self, rec: &AccountRecord, acc: &Account, cfg: &Mutex<AppConfig>) {
        if !cfg!(windows) || self.is_active() {
            return;
        }
        let name = lock_unpoisoned(cfg).device_name.clone();
        let (watcher, rx) = start_ble_watcher_for(&rec.user_id);
        let (peripheral, inbound) = start_ble_peripheral_for(&rec.user_id, &name, acc.device_type);
        let now = Instant::now();
        self.radio = Some(Radio {
            watcher,
            rx,
            peripheral,
            inbound,
            restarting: Arc::default(),
            last_cycle: now,
            last_start: now,
            foreground_until: None,
        });
    }

    pub(super) fn rename(&mut self, rec: &AccountRecord, acc: &Account, name: &str) {
        if let Some(r) = &mut self.radio {
            r.restart_peripheral(&rec.user_id, name, acc.device_type);
        }
    }

    pub(super) fn foreground(&mut self) {
        if let Some(r) = &mut self.radio {
            r.foreground_until = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    pub(super) async fn recv(&mut self) -> Option<Event> {
        let r = self.radio.as_mut()?;
        tokio::select! {
            Some(c) = recv_ble_inbound(r.inbound.as_mut()) => Some(Event::Inbound(c)),
            Some(ev) = recv_ble_event(r.rx.as_mut()) => Some(Event::Discovery(ev)),
            else => None,
        }
    }

    pub(super) fn tick(
        &mut self,
        rec: &AccountRecord,
        acc: &Account,
        cfg: &Mutex<AppConfig>,
    ) -> bool {
        let Some(r) = &mut self.radio else {
            return false;
        };
        let now = Instant::now();
        let foreground = r.foreground_until.is_some_and(|end| now < end);
        let retry = if foreground {
            BLE_RESTART_RETRY_FG
        } else {
            BLE_RESTART_RETRY_BG
        };
        let watcher_down = r.watcher.as_ref().is_none_or(|w| !w.is_healthy())
            || r.rx.as_ref().is_none_or(|rx| rx.is_closed());
        let peripheral_down = r.peripheral.as_ref().is_none_or(|p| !p.is_healthy())
            || r.inbound.as_ref().is_none_or(|rx| rx.is_closed());
        if (watcher_down || peripheral_down) && now.duration_since(r.last_start) >= retry {
            r.last_start = now;
            if watcher_down {
                (r.watcher, r.rx) = start_ble_watcher_for(&rec.user_id);
                r.last_cycle = now;
            }
            if peripheral_down {
                let name = lock_unpoisoned(cfg).device_name.clone();
                r.restart_peripheral(&rec.user_id, &name, acc.device_type);
            }
        } else if let Some(watcher) = &r.watcher
            && !watcher_down
        {
            let (cycle, toggle) = should_cycle_ble_watcher(
                foreground,
                watcher.stats(),
                now.duration_since(r.last_cycle),
            );
            if cycle && spawn_ble_restart(&r.watcher, &r.restarting, toggle) {
                r.last_cycle = now;
            }
        }
        let count = self.devices.len();
        self.devices
            .retain(|_, (_, seen)| now.saturating_duration_since(*seen) < DEVICE_TTL);
        self.devices.len() != count
    }

    pub(super) fn update(&mut self, event: BleEvent, now: Instant) -> bool {
        match event {
            BleEvent::Removed { address } => self.devices.remove(&address).is_some(),
            BleEvent::Upsert(dev) => {
                if dev.service_uuid != UUID_FCC0_16 {
                    return false;
                }
                if dev.advertisement.same_account != Some(true)
                    || mi_core::config::is_pc_device_type(dev.advertisement.device_type.into())
                {
                    return self.devices.remove(&dev.address).is_some();
                }
                let old = self.devices.get(&dev.address);
                if old.is_none() && self.devices.len() >= MAX_NEARBY {
                    return false;
                }
                let changed = old.is_none_or(|(prev, seen)| {
                    prev.name != dev.name
                        || prev.advertisement.device_type != dev.advertisement.device_type
                        || now.saturating_duration_since(*seen) >= DEVICE_TTL
                });
                self.devices.insert(dev.address.clone(), (dev, now));
                changed
            }
        }
    }

    pub(super) fn append_targets(&self, targets: &mut Vec<DeviceEndpoint>, now: Instant) {
        for (dev, seen) in self.devices.values() {
            if now.saturating_duration_since(*seen) < DEVICE_TTL {
                targets.push(endpoint(dev));
            }
        }
    }

    pub(super) fn selected(&self, ep: &DeviceEndpoint, now: Instant) -> Option<BleDevice> {
        let (dev, seen) = self.devices.get(ep.instance.strip_prefix("ble:")?)?;
        (now.saturating_duration_since(*seen) < DEVICE_TTL && endpoint(dev) == *ep)
            .then(|| dev.clone())
    }
}

impl Radio {
    fn restart_peripheral(&mut self, uid: &str, name: &str, device_type: u32) {
        let _ = self.peripheral.take();
        self.inbound = None;
        (self.peripheral, self.inbound) = start_ble_peripheral_for(uid, name, device_type);
    }
}

pub(super) async fn connect_ble_with_p2p(
    acc: &Account,
    ble_dev: &BleDevice,
    device_name: String,
    on_stage: impl Fn(&str),
) -> Result<Session, String> {
    let wlan = mi_core::transport::p2p_win::detect_wlan()
        .await
        .ok_or_else(|| {
            "本机未检测到可用 Wi-Fi 网卡，无法通过蓝牙升级至 Wi-Fi 直连发送文件".to_string()
        })?;
    let opts = ConnectOptions {
        device_name,
        wifi_capabilities: Some(wlan.capabilities),
        p2p_device_address: Some(wlan.mac_address.clone()),
        prefer_p2p_upgrade: true,
        ..Default::default()
    };
    on_stage("正在连接蓝牙设备…");
    let sess = Session::connect_ble(acc, ble_dev, opts)
        .await
        .map_err(|e| format!("{e:#}"))?;
    let _inbound_guard = mi_core::transport::p2p_win::spawn_inbound_p2p_handler(
        sess.clone(),
        wlan.interface_name.clone(),
        wlan.mac_address.clone(),
    );
    if sess.link_kind() == Some(mi_core::session::LinkKind::Ble) {
        on_stage("正在唤醒手机 Wi-Fi 直连…");
        if let Err(err) = mi_core::transport::p2p_win::upgrade_ble_to_p2p(
            &sess,
            wlan.interface_name,
            wlan.mac_address,
            Duration::from_secs(25),
        )
        .await
        {
            let _ = tokio::time::timeout(Duration::from_secs(2), sess.close()).await;
            return Err(format!("蓝牙升级 Wi-Fi 直连失败：{err:#}"));
        }
    }
    Ok(sess)
}

const BLE_FG_CYCLE_IDLE: Duration = Duration::from_secs(4);
const BLE_FG_CYCLE_ACTIVE: Duration = Duration::from_secs(8);
const BLE_BG_CYCLE_IDLE: Duration = Duration::from_secs(12);
const BLE_RESTART_RETRY_FG: Duration = Duration::from_secs(3);
const BLE_RESTART_RETRY_BG: Duration = Duration::from_secs(15);

fn should_cycle_ble_watcher(
    foreground: bool,
    stats: mi_core::ble::BleWatcherStats,
    elapsed_since_cycle: Duration,
) -> (bool, bool) {
    let no_recent_lyra = stats.ms_since_last_lyra.is_none_or(|ms| ms >= 3_500);
    if foreground {
        if no_recent_lyra {
            let toggle_ext = stats.raw_ads == 0;
            (elapsed_since_cycle >= BLE_FG_CYCLE_IDLE, toggle_ext)
        } else {
            (elapsed_since_cycle >= BLE_FG_CYCLE_ACTIVE, false)
        }
    } else {
        let no_recent_raw = stats.ms_since_last_raw.is_none_or(|ms| ms >= 10_000);
        if no_recent_raw || no_recent_lyra {
            let toggle_ext = stats.raw_ads == 0;
            (elapsed_since_cycle >= BLE_BG_CYCLE_IDLE, toggle_ext)
        } else {
            (false, false)
        }
    }
}

fn spawn_ble_restart(
    watcher: &Option<Arc<BleWatcher>>,
    restarting: &Arc<AtomicBool>,
    toggle_extended_if_empty: bool,
) -> bool {
    let Some(w) = watcher.clone() else {
        return false;
    };
    if restarting
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    let flag = restarting.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(err) = w.restart(toggle_extended_if_empty) {
            tracing::warn!(target: "ble", "[ble] watcher restart failed: {err:#}");
        }
        flag.store(false, Ordering::Release);
    });
    true
}

fn start_ble_watcher_for(
    uid: &str,
) -> (Option<Arc<BleWatcher>>, Option<tmpsc::Receiver<BleEvent>>) {
    match mi_core::ble::BleWatcher::start(uid) {
        Ok((w, rx)) => (Some(Arc::new(w)), Some(rx)),
        Err(err) => {
            tracing::warn!("BLE nearby discovery unavailable (continuing LAN-only): {err:#}");
            (None, None)
        }
    }
}

fn start_ble_peripheral_for(
    uid: &str,
    device_name: &str,
    device_type: u32,
) -> (
    Option<BlePeripheral>,
    Option<tmpsc::Receiver<BleInboundConnection>>,
) {
    match BlePeripheral::start(uid, device_name, device_type as u8) {
        Ok((p, rx)) => (Some(p), Some(rx)),
        Err(err) => {
            tracing::warn!(
                "BLE peripheral advertiser unavailable (Phone->PC off-LAN disabled): {err:#}"
            );
            (None, None)
        }
    }
}

async fn recv_ble_inbound(
    rx: Option<&mut tmpsc::Receiver<BleInboundConnection>>,
) -> Option<BleInboundConnection> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_inbound_ble_connection<F>(
    conn: BleInboundConnection,
    synthetic_key: PeerKey,
    acc: Account,
    device_name: String,
    cfg: Arc<Mutex<AppConfig>>,
    auto_accept_flag: Arc<AtomicBool>,
    account_epoch_shared: Arc<AtomicU64>,
    cb_state: SharedClipboardState,
    clip_policy_rx: tokio::sync::watch::Receiver<ClipboardSyncPolicy>,
    confirm_offer: Option<PeerConfirmOfferFn>,
    emit: F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    let peer_addr = conn.address.clone();
    let peer_label = if conn.name.is_empty() || conn.name == "Xiaomi Device" {
        format!("蓝牙设备 ({peer_addr})")
    } else {
        conn.name.clone()
    };
    let wlan = mi_core::transport::p2p_win::detect_wlan().await;
    let opts = ConnectOptions {
        device_name: device_name.clone(),
        wifi_capabilities: wlan.as_ref().map(|w| w.capabilities),
        p2p_device_address: wlan.as_ref().map(|w| w.mac_address.clone()),
        // An inbound BLE session has no shared LAN; it MUST allow Wi-Fi Direct
        // upgrade whenever a WLAN adapter is present, regardless of the LAN
        // `high_speed_transfer` preference.
        prefer_p2p_upgrade: wlan.is_some(),
        ..Default::default()
    };
    let (sess, waiting) = match Session::accept_ble(
        &acc,
        peer_addr.clone(),
        peer_label.clone(),
        conn.channel,
        opts,
    ) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::warn!(target: "ble", "[ble-srv] accept_ble failed ({peer_addr}): {err:#}");
            return;
        }
    };
    let _inbound_guard = wlan.map(|w| {
        mi_core::transport::p2p_win::spawn_inbound_p2p_handler(
            sess.clone(),
            w.interface_name,
            w.mac_address,
        )
    });
    let mut events = sess.events();
    if !matches!(
        tokio::time::timeout(Duration::from_secs(25), waiting).await,
        Ok(Ok(Ok(())))
    ) {
        let _ = sess.close().await;
        return;
    }
    let ep = DeviceEndpoint {
        local_ip: Ipv4Addr::UNSPECIFIED,
        ip: Ipv4Addr::UNSPECIFIED,
        port: 0,
        name: peer_label.clone(),
        device_type: 1,
        instance: format!("ble-in:{peer_addr}"),
    };
    // An unsolicited BLE name cannot opt a peer into a LAN clipboard allowlist.
    let ble_peer_identity = Arc::new(Mutex::new(Default::default()));
    let (receive_task, clipboard_task) = spawn_peer_workers(
        Arc::new(Mutex::new(synthetic_key)),
        &ep,
        &sess,
        ble_peer_identity,
        device_name,
        cfg,
        auto_accept_flag,
        account_epoch_shared,
        cb_state,
        clip_policy_rx,
        confirm_offer,
        emit.clone(),
    );
    emit(DaemonEvent::Log(format!(
        "手机已通过蓝牙连接本机：{peer_label}"
    )));
    loop {
        if sess.is_closed() {
            break;
        }
        match events.recv().await {
            Ok(SessionEvent::Disconnected(reason)) => {
                tracing::info!(target: "ble", "[ble-srv] inbound BLE session disconnected ({peer_label}): {reason}");
                break;
            }
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
    receive_task.abort();
    clipboard_task.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), sess.close()).await;
}

async fn recv_ble_event(rx: Option<&mut tmpsc::Receiver<BleEvent>>) -> Option<BleEvent> {
    match rx {
        Some(r) => r.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(addr: u64) -> BleDevice {
        BleDevice {
            bt_address: addr,
            address: BleDevice::format_bt_address(addr),
            name: "Phone".into(),
            rssi: None,
            service_uuid: UUID_FCC0_16,
            advertisement: mi_core::ble::BleAdvertisement {
                flags: 1,
                device_type: 1,
                advertising_id: 88,
                same_account: Some(true),
                name: None,
                records: Vec::new(),
            },
        }
    }

    #[test]
    fn only_the_selected_live_address_can_receive_a_ble_send() {
        let now = Instant::now();
        let mut nearby = Nearby::default();
        let a = device(1);
        let b = device(2);
        assert!(nearby.update(BleEvent::Upsert(a.clone()), now));
        assert!(nearby.update(BleEvent::Upsert(b.clone()), now));
        assert!(!nearby.update(BleEvent::Upsert(a.clone()), now));
        let mut targets = vec![];
        nearby.append_targets(&mut targets, now);
        assert_eq!(targets, [endpoint(&a), endpoint(&b)]);
        assert_eq!(nearby.selected(&targets[1], now), Some(b.clone()));
        assert!(nearby.selected(&targets[1], now + DEVICE_TTL).is_none());
        nearby.update(BleEvent::Removed { address: b.address }, now);
        assert!(nearby.selected(&targets[1], now).is_none());
        let mut changed = a;
        changed.advertisement.same_account = Some(false);
        nearby.update(BleEvent::Upsert(changed), now);
        assert!(nearby.selected(&targets[0], now).is_none());
    }

    #[test]
    fn should_cycle_ble_watcher_is_more_aggressive_in_foreground() {
        let idle = mi_core::ble::BleWatcherStats::default();
        assert_eq!(
            should_cycle_ble_watcher(true, idle, Duration::from_secs(3)),
            (false, true)
        );
        assert_eq!(
            should_cycle_ble_watcher(true, idle, Duration::from_secs(4)),
            (true, true)
        );
        assert_eq!(
            should_cycle_ble_watcher(false, idle, Duration::from_secs(11)),
            (false, true)
        );
        assert_eq!(
            should_cycle_ble_watcher(false, idle, Duration::from_secs(12)),
            (true, true)
        );

        let active_lyra = mi_core::ble::BleWatcherStats {
            raw_ads: 10,
            lyra_ads: 3,
            ms_since_last_raw: Some(500),
            ms_since_last_lyra: Some(800),
            ..Default::default()
        };
        assert_eq!(
            should_cycle_ble_watcher(false, active_lyra, Duration::from_secs(60)),
            (false, false)
        );
        assert_eq!(
            should_cycle_ble_watcher(true, active_lyra, Duration::from_secs(7)),
            (false, false)
        );
        assert_eq!(
            should_cycle_ble_watcher(true, active_lyra, Duration::from_secs(8)),
            (true, false)
        );
    }
}
