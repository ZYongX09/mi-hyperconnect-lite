//! Desktop-only NetworkManager scan and activation tracking. File transfers keep their own policy.
use super::{
    ACTIVATED, ACTIVE, Activation, DEVICE, Lease, Outcome, OwnedObjectPath, POLL, Result, WIRELESS,
    WifiInfo, group_candidate, proxy,
};
use anyhow::ensure;
use futures_lite::StreamExt;
use std::{net::Ipv4Addr, time::Duration};
use tokio::time::{Instant, timeout_at};
use zbus::proxy::SignalStream;

pub(super) struct Scan {
    last: i64,
    refreshed: Option<Instant>,
    candidate: Option<OwnedObjectPath>,
}

impl Scan {
    pub(super) fn new(last: i64) -> Self {
        Self {
            last,
            refreshed: None,
            candidate: None,
        }
    }

    pub(super) fn settling(&self) -> bool {
        self.candidate.is_some() && self.refreshed.is_some()
    }

    pub(super) fn observe(
        &mut self,
        last: i64,
        candidate: Option<OwnedObjectPath>,
        now: Instant,
    ) -> Option<OwnedObjectPath> {
        // With iwd, LastScan can advance before the AP list refreshes; an existing
        // AP's LastSeen is not necessarily updated. Recheck across separate polls.
        if last > self.last && last >= 0 {
            self.last = last;
            self.refreshed = Some(now);
            self.candidate = None;
        }
        let stable = candidate == self.candidate;
        self.candidate = candidate;
        if last == self.last
            && stable
            && self
                .refreshed
                .is_some_and(|start| now.duration_since(start) >= Duration::from_millis(1200))
        {
            self.candidate.take()
        } else {
            None
        }
    }
}

impl Activation {
    pub(super) async fn check_cast(
        &self,
        wifi: &WifiInfo,
    ) -> Result<Option<SignalStream<'static>>> {
        let dev = proxy(&self.bus, self.device.as_str(), DEVICE).await?;
        // The transient FAILED state can disappear before the first property poll.
        let changes = dev.receive_signal("StateChanged").await.ok();
        let wireless = proxy(&self.bus, self.device.as_str(), WIRELESS).await?;
        let current = group_candidate(&self.bus, &wireless, wifi.ssid.as_bytes(), true).await?;
        ensure!(current.as_ref() == Some(&self.ap), "desktop group changed");
        ensure!(
            dev.get_property::<OwnedObjectPath>("ActiveConnection")
                .await?
                == self.original,
            "connection changed before activation"
        );
        Ok(changes)
    }
}

const PREPARE: u32 = 40;
const CONFIG: u32 = 50;
const NEED_AUTH: u32 = 60;
const IP_CONFIG: u32 = 70;
const IP_CHECK: u32 = 80;
const SECONDARIES: u32 = 90;
const FAILED: u32 = 120;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Stage {
    #[default]
    Starting,
    Associating,
    Authenticating,
    Addressing,
    Activated,
}

impl Stage {
    fn failure(self) -> Outcome {
        match self {
            Self::Starting => Outcome::DirectActivationFailed,
            Self::Associating => Outcome::DirectAssociationFailed,
            Self::Authenticating => Outcome::DirectWifiAuthFailed,
            Self::Addressing => Outcome::DirectDhcpFailed,
            Self::Activated => Outcome::DirectAddressFailed,
        }
    }

    fn observe(&mut self, state: u32, reason: u32) -> std::result::Result<(), Outcome> {
        match state {
            PREPARE | CONFIG => *self = Self::Associating,
            NEED_AUTH => *self = Self::Authenticating,
            IP_CONFIG | IP_CHECK | SECONDARIES => *self = Self::Addressing,
            ACTIVATED if *self != Self::Starting => *self = Self::Activated,
            FAILED if *self != Self::Starting => {
                // NMDeviceStateReason, not NMActiveConnectionStateReason. iwd maps
                // some generic connection failures to NO_SECRETS as well.
                return Err(match reason {
                    7 => Outcome::DirectWifiAuthFailed,
                    8..=11 | 53 => Outcome::DirectAssociationFailed,
                    5 | 6 | 15..=17 => Outcome::DirectDhcpFailed,
                    _ => self.failure(),
                });
            }
            _ => {}
        }
        Ok(())
    }
}

impl Lease {
    pub(super) async fn wait_for_cast_ip(
        &self,
        iface: &str,
        peer: Ipv4Addr,
        mut changes: Option<SignalStream<'static>>,
        deadline: Instant,
    ) -> std::result::Result<Ipv4Addr, Outcome> {
        let mut stage = Stage::Starting;
        let wait = async {
            let dev = proxy(&self.bus, self.device.as_str(), DEVICE)
                .await
                .map_err(|_| Outcome::DirectActivationFailed)?;
            let active = proxy(&self.bus, self.active.as_str(), ACTIVE)
                .await
                .map_err(|_| Outcome::DirectActivationFailed)?;
            let mut ended = false;
            let mut poll = tokio::time::interval(POLL);
            poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    biased;
                    signal = async {
                        match &mut changes {
                            Some(stream) => stream.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        let Some(message) = signal else { changes = None; continue };
                        if let Ok((new, old, reason)) = message.body().deserialize::<(u32, u32, u32)>() {
                            if new == FAILED && stage == Stage::Starting {
                                stage.observe(old, 0)?;
                            }
                            stage.observe(new, reason)?;
                        }
                        continue;
                    }
                    _ = poll.tick() => {}
                }
                // Drain any final device signal even if NM already dropped the active object.
                if ended {
                    return Err(stage.failure());
                }
                let current = dev
                    .get_property::<OwnedObjectPath>("ActiveConnection")
                    .await
                    .ok();
                let ours = current.as_ref() == Some(&self.active);
                if ours
                    && let Ok((state, reason)) = dev.get_property::<(u32, u32)>("StateReason").await
                {
                    if state == FAILED && stage == Stage::Starting {
                        stage = Stage::Associating;
                    }
                    stage.observe(state, reason)?;
                }
                match active.get_property::<u32>("State").await {
                    Ok(0 | 1) => {}
                    Ok(2) if ours => {
                        stage = Stage::Activated;
                        if let Some(ip) = super::local_address(iface, peer)
                            .map_err(|_| Outcome::DirectAddressFailed)?
                        {
                            return Ok(ip);
                        }
                    }
                    Ok(2) => return Err(Outcome::DirectActivationFailed),
                    _ => ended = true,
                }
            }
        };
        match timeout_at(deadline, wait).await {
            Ok(result) => result,
            Err(_) => Err(stage.failure()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cached_group_must_survive_a_scan_and_a_second_observation() {
        let path = |name: &str| Some(OwnedObjectPath::try_from(name).unwrap());
        let start = Instant::now();
        let mut scan = Scan::new(111);
        assert!(scan.observe(111, path("/old"), start).is_none());
        assert!(!scan.settling());
        assert!(scan.observe(112, path("/old"), start).is_none());
        assert!(scan.settling());
        assert!(
            scan.observe(112, path("/old"), start + Duration::from_millis(400))
                .is_none()
        );
        let later = start + Duration::from_secs(2);
        assert!(scan.observe(112, None, later).is_none());
        assert!(!scan.settling());
        assert!(scan.observe(112, path("/new"), later).is_none());
        assert_eq!(scan.observe(112, path("/new"), later + POLL), path("/new"));
        let mut none = Scan::new(-1);
        assert!(none.observe(-1, path("/old"), start).is_none());
        assert!(none.observe(-1, path("/old"), later).is_none());
    }

    #[test]
    fn a_failed_radio_attempt_is_not_a_dhcp_timeout() {
        let mut join = Stage::Starting;
        for state in [110, 30, PREPARE, CONFIG] {
            join.observe(state, 0).unwrap();
        }
        assert_eq!(join.failure(), Outcome::DirectAssociationFailed);
        assert_eq!(join.observe(FAILED, 7), Err(Outcome::DirectWifiAuthFailed));
        for reason in [8, 9, 10, 11, 53] {
            assert_eq!(
                join.observe(FAILED, reason),
                Err(Outcome::DirectAssociationFailed)
            );
        }
        join.observe(NEED_AUTH, 0).unwrap();
        assert_eq!(join.failure(), Outcome::DirectWifiAuthFailed);
        join.observe(IP_CONFIG, 0).unwrap();
        assert_eq!(join.failure(), Outcome::DirectDhcpFailed);
        for reason in [5, 6, 15, 16, 17] {
            assert_eq!(join.observe(FAILED, reason), Err(Outcome::DirectDhcpFailed));
        }
        join.observe(ACTIVATED, 0).unwrap();
        assert_eq!(join.failure(), Outcome::DirectAddressFailed);
    }
}
