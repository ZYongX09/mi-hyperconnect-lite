use std::time::{Duration, Instant};

// NetworkManager can take 12 s to restore the previous profile; allow another
// heartbeat interval and scheduling jitter without changing the normal idle timeout.
const RESTORE_GRACE: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(super) enum LanHandoff {
    #[default]
    Normal,
    Displaced,
    Restoring(Instant),
}

impl LanHandoff {
    pub(super) fn secondary_ended(&mut self, now: Instant) {
        if matches!(self, Self::Displaced) {
            *self = Self::Restoring(now);
        }
    }

    pub(super) fn defers_idle(
        &self,
        now: Instant,
        last_lan_rx: Instant,
        direct_active: bool,
    ) -> bool {
        match self {
            Self::Normal => false,
            Self::Displaced => direct_active,
            Self::Restoring(start) => {
                last_lan_rx <= *start && now.duration_since(*start) < RESTORE_GRACE
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_displaced_session_survives_a_long_transfer() {
        let start = Instant::now();
        let now = start + Duration::from_secs(120);
        let mut wired = LanHandoff::default();
        assert!(!wired.defers_idle(now, start, true));
        wired.secondary_ended(now);
        assert!(!wired.defers_idle(now, start, false));
        assert!(LanHandoff::Displaced.defers_idle(now, start, true));
        assert!(!LanHandoff::Displaced.defers_idle(now, start, false));
    }

    #[test]
    fn return_to_lan_is_bounded_and_new_traffic_ends_grace() {
        let start = Instant::now();
        for seconds in [14, 120] {
            let end = start + Duration::from_secs(seconds);
            let mut handoff = LanHandoff::Displaced;
            handoff.secondary_ended(end);
            assert!(handoff.defers_idle(end + Duration::from_secs(4), start, false));
            assert!(handoff.defers_idle(end + Duration::from_secs(17), start, false));
            assert!(!handoff.defers_idle(
                end + Duration::from_secs(19),
                end + Duration::from_secs(1),
                false
            ));
            handoff.secondary_ended(end + Duration::from_secs(15));
            assert!(!handoff.defers_idle(end + RESTORE_GRACE, start, false));
        }
    }
}
