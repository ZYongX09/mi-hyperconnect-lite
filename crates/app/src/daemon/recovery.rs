//! Short-lived reconnect hints, scoped to the current signed-in daemon. A hint
//! is never a UI device and never authorizes a transfer.
use super::{DeviceEndpoint, PeerKey};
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
}

impl ExpectedPeer {
    pub fn on_network(&self, profile: Option<&str>, now: Instant) -> bool {
        now < self.expires && profile == Some(self.profile.as_str())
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

impl RecentPeers {
    pub fn remember(
        &mut self,
        ep: &DeviceEndpoint,
        id: Option<&str>,
        profile: Option<&str>,
        now: Instant,
    ) -> bool {
        let (Some(id), Some(profile)) = (id, profile) else {
            return false;
        };
        if !(8..=256).contains(&id.len())
            || !id.bytes().all(|b| b.is_ascii_graphic())
            || profile.is_empty()
            || ep.port == 0
            || !ep.ip.is_private()
            || !ep.local_ip.is_private()
            || ep.ip == ep.local_ip
            || ep.ip.octets()[..3] == [192, 168, 49]
        {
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
                },
                attempts: 0,
                retry_at: now,
            },
        );
        true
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
        self.0.retain(|_, h| now < h.expected.expires);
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
