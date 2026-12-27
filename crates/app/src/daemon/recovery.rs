//! Reconnect hints are scoped to the signed-in account and original network.
//! A hint is never a UI device and never authorizes a transfer.
#[cfg(target_os = "linux")]
mod disk;
use super::{DeviceEndpoint, PeerKey};
#[cfg(target_os = "linux")]
pub(super) use disk::PeerHistory;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(180);
const MAX_RECENT: usize = 8;
const RETRY_AFTER: [u64; 3] = [2, 10, 30];

#[derive(Clone)]
pub(super) struct ExpectedPeer {
    pub profile: String,
    pub device_id: String,
    expires: Instant,
    boot_expires: Option<std::time::SystemTime>,
    pub(super) needs_live_label: bool,
}

impl ExpectedPeer {
    pub(super) fn is_boot_hint(&self) -> bool {
        self.boot_expires.is_some()
    }

    fn valid(&self, now: Instant) -> bool {
        now < self.expires
            && self
                .boot_expires
                .is_none_or(|end| std::time::SystemTime::now() < end)
    }

    pub fn on_network(&self, profile: Option<&str>, now: Instant) -> bool {
        self.valid(now) && profile == Some(self.profile.as_str())
    }

    pub fn matches(&self, id: Option<&str>, profile: Option<&str>, now: Instant) -> bool {
        self.on_network(profile, now) && id == Some(self.device_id.as_str())
    }
}

pub(super) enum ConnectReason {
    Discovery,
    Manual,
    Send,
    Recover(ExpectedPeer),
}

struct Hint {
    endpoint: DeviceEndpoint,
    expected: ExpectedPeer,
    attempts: usize,
    retry_at: Instant,
}

#[derive(Default)]
pub(super) struct RecentPeers(BTreeMap<PeerKey, Hint>);

fn admissible(ep: &DeviceEndpoint, id: &str, profile: &str) -> bool {
    (8..=256).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_graphic())
        && !profile.is_empty()
        && ep.port != 0
        && ep.ip.is_private()
        && ep.local_ip.is_private()
        && ep.ip != ep.local_ip
        && ep.ip.octets()[..3] != [192, 168, 49]
        && ep.local_ip.octets()[..3] != [192, 168, 49]
}

impl RecentPeers {
    pub fn remember_session(
        &mut self,
        ep: &DeviceEndpoint,
        id: Option<&str>,
        profile: Option<&str>,
        now: Instant,
        needs_live_label: bool,
    ) -> bool {
        let (Some(id), Some(profile)) = (id, profile) else {
            return false;
        };
        if !admissible(ep, id, profile) {
            return false;
        }
        self.forget(ep, Some(id));
        if self.0.len() >= MAX_RECENT
            && let Some((&oldest, _)) = self.0.iter().min_by_key(|(_, h)| h.expected.expires)
        {
            self.0.remove(&oldest);
        }
        self.0.insert(
            (ep.ip, ep.port),
            Hint {
                endpoint: ep.clone(),
                expected: ExpectedPeer {
                    profile: profile.to_owned(),
                    device_id: id.to_owned(),
                    expires: now + TTL,
                    boot_expires: None,
                    needs_live_label,
                },
                attempts: 0,
                retry_at: now,
            },
        );
        true
    }

    #[cfg(target_os = "linux")]
    fn remember_boot(
        &mut self,
        ep: &DeviceEndpoint,
        id: &str,
        profile: &str,
        now: Instant,
        remaining: Duration,
        wall: std::time::SystemTime,
    ) -> bool {
        let remaining = remaining.min(TTL);
        let Some(expires) = wall.checked_add(remaining) else {
            return false;
        };
        if remaining.is_zero() || !self.remember_session(ep, Some(id), Some(profile), now, true) {
            return false;
        }
        let Some(hint) = self.0.get_mut(&(ep.ip, ep.port)) else {
            return false;
        };
        hint.expected.expires = now + remaining;
        hint.expected.boot_expires = Some(expires);
        // Let fresh advertisements win; the saved endpoint gets just one handshake.
        hint.retry_at = now + Duration::from_secs(3);
        hint.attempts = RETRY_AFTER.len();
        true
    }

    /// Only re-arm a boot hint when preflight failed before sending any handshake.
    pub fn defer_boot(&mut self, ep: DeviceEndpoint, expected: ExpectedPeer, now: Instant) {
        if expected.is_boot_hint()
            && expected.valid(now)
            && self.0.len() < MAX_RECENT
            && !self.0.values().any(|h| {
                h.expected.device_id == expected.device_id || h.endpoint.instance == ep.instance
            })
        {
            self.0.entry((ep.ip, ep.port)).or_insert(Hint {
                endpoint: ep,
                expected,
                attempts: RETRY_AFTER.len(),
                retry_at: now + Duration::from_secs(12),
            });
        }
    }

    pub fn forget(&mut self, ep: &DeviceEndpoint, id: Option<&str>) {
        self.0.retain(|key, hint| {
            *key != (ep.ip, ep.port)
                && id != Some(hint.expected.device_id.as_str())
                && (ep.instance.is_empty() || ep.instance != hint.endpoint.instance)
        });
    }

    /// At most one attempt per tick. No interface, an occupied slot or a live
    /// advertisement must not consume the retry budget.
    pub fn next(
        &mut self,
        now: Instant,
        eligible: impl Fn(&DeviceEndpoint) -> bool,
    ) -> Option<(DeviceEndpoint, ExpectedPeer)> {
        self.0.retain(|_, h| h.expected.valid(now));
        let key = *self
            .0
            .iter()
            .filter(|(_, h)| now >= h.retry_at && eligible(&h.endpoint))
            .min_by_key(|(_, h)| h.retry_at)?
            .0;
        let hint = self.0.get_mut(&key)?;
        let candidate = (hint.endpoint.clone(), hint.expected.clone());
        if let Some(&delay) = RETRY_AFTER.get(hint.attempts) {
            hint.retry_at = now + Duration::from_secs(delay);
            hint.attempts += 1;
        } else {
            self.0.remove(&key);
        }
        Some(candidate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    impl RecentPeers {
        fn remember(
            &mut self,
            ep: &DeviceEndpoint,
            id: Option<&str>,
            profile: Option<&str>,
            now: Instant,
        ) -> bool {
            self.remember_session(ep, id, profile, now, false)
        }
    }

    fn phone() -> DeviceEndpoint {
        let mut ep = DeviceEndpoint::new(
            Ipv4Addr::new(192, 168, 1, 2),
            Ipv4Addr::new(192, 168, 1, 3),
            4455,
        );
        ep.instance = "test.local.".into();
        ep
    }

    #[test]
    fn recovery_is_bounded_and_never_consumes_budget_while_off_network() {
        let start = Instant::now();
        let mut cache = RecentPeers::default();
        assert!(cache.remember(&phone(), Some("original-phone"), Some("wifi"), start));
        for _ in 0..11 {
            assert!(cache.next(start, |_| false).is_none());
        }
        for tick in [0, 2, 12, 42] {
            let at = start + Duration::from_secs(tick);
            assert!(cache.next(at, |_| true).is_some());
            assert!(cache.next(at, |_| true).is_none());
        }
        assert!(
            cache
                .next(start + Duration::from_secs(120), |_| true)
                .is_none()
        );
    }

    #[test]
    fn stale_addresses_are_not_identity_or_authorization() {
        let now = Instant::now();
        let mut cache = RecentPeers::default();
        assert!(!cache.remember(&phone(), None, Some("wifi"), now));
        assert!(!cache.remember(&phone(), Some("original-phone"), None, now));
        for ip in [
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::new(192, 168, 49, 1),
            phone().local_ip,
        ] {
            assert!(!cache.remember(
                &DeviceEndpoint { ip, ..phone() },
                Some("original-phone"),
                Some("wifi"),
                now
            ));
        }
        assert!(cache.remember(&phone(), Some("original-phone"), Some("wifi"), now));
        let (_, hint) = cache.next(now, |_| true).unwrap();
        assert!(!hint.matches(Some("original-other"), Some("wifi"), now));
        assert!(!hint.matches(None, Some("wifi"), now));
        assert!(!hint.matches(Some("original-phone"), Some("work"), now));
        assert!(hint.matches(Some("original-phone"), Some("wifi"), now));
        assert!(!hint.matches(Some("original-phone"), Some("wifi"), now + TTL));
        assert!(cache.next(now + TTL, |_| true).is_none());
    }

    #[test]
    fn bounded_queue_gives_other_peers_a_turn() {
        let now = Instant::now();
        let mut cache = RecentPeers::default();
        for i in 0..=MAX_RECENT {
            let mut ep = phone();
            ep.port += i as u16;
            ep.instance = format!("test-{i}.local.");
            assert!(cache.remember(
                &ep,
                Some(&format!("test-phone-{i}")),
                Some("wifi"),
                now + Duration::from_secs(i as u64)
            ));
        }
        let tick = now + Duration::from_secs(MAX_RECENT as u64);
        let mut ports = std::collections::BTreeSet::new();
        while let Some((ep, _)) = cache.next(tick, |_| true) {
            assert!(ports.insert(ep.port));
        }
        assert_eq!(ports.len(), MAX_RECENT);
        assert!(!ports.contains(&phone().port));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn boot_preflight_can_wait_for_network_but_not_extend_or_replace_a_hint() {
        let now = Instant::now();
        let mut cache = RecentPeers::default();
        let wall = std::time::SystemTime::now();
        assert!(cache.remember_boot(&phone(), "original-phone", "wifi", now, TTL, wall));
        assert!(cache.next(now, |_| true).is_none());
        let tick = now + Duration::from_secs(4);
        let (ep, expected) = cache.next(tick, |_| true).unwrap();
        assert!(expected.is_boot_hint());
        assert!(!expected.on_network(Some("elsewhere"), tick));
        cache.defer_boot(ep, expected, tick);
        assert!(cache.next(tick, |_| true).is_none());
        let (ep, expected) = cache
            .next(tick + Duration::from_secs(12), |_| true)
            .unwrap();
        assert!(!expected.matches(Some("original-phone"), Some("wifi"), now + TTL));
        assert!(cache.remember(&ep, Some("another-phone"), Some("wifi"), tick));
        cache.defer_boot(ep, expected, tick);
        let (_, next) = cache.next(tick, |_| true).unwrap();
        assert_eq!(next.device_id, "another-phone");
        assert!(!next.is_boot_hint());
    }

    #[test]
    fn a_second_disconnect_cannot_promote_a_cached_clipboard_label() {
        let now = Instant::now();
        let mut cache = RecentPeers::default();
        for pending in [true, false] {
            assert!(cache.remember_session(
                &phone(),
                Some("original-phone"),
                Some("wifi"),
                now,
                pending
            ));
            let (_, expected) = cache.next(now, |_| true).unwrap();
            assert!(!expected.is_boot_hint());
            assert_eq!(expected.needs_live_label, pending);
        }
    }

    #[test]
    fn fresh_address_or_successful_login_supersedes_the_old_endpoint() {
        let now = Instant::now();
        let mut cache = RecentPeers::default();
        cache.remember(&phone(), Some("original-phone"), Some("wifi"), now);
        let mut moved = phone();
        moved.port += 1;
        cache.forget(&moved, None);
        assert!(cache.next(now, |_| true).is_none());
        cache.remember(&phone(), Some("original-phone"), Some("wifi"), now);
        moved.instance = "other.local.".into();
        cache.forget(&moved, Some("original-phone"));
        assert!(cache.next(now, |_| true).is_none());
    }
}
