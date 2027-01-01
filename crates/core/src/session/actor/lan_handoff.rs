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

    // Switching back to the LAN profile does not establish that the old session survived.
    pub(super) fn resumed(&mut self, last_lan_rx: Option<Instant>) -> bool {
        if matches!(self, Self::Restoring(start) if last_lan_rx.is_some_and(|rx| rx > *start)) {
            *self = Self::Normal;
            return true;
        }
        false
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
    fn only_fresh_primary_traffic_reopens_desktop_after_displacement() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        let mut handoff = LanHandoff::Displaced;
        assert!(!handoff.resumed(Some(later)));
        handoff.secondary_ended(now);
        assert!(!handoff.resumed(None));
        assert!(!handoff.resumed(Some(now)));
        assert!(handoff.defers_idle(later, now, false));
        assert!(handoff.resumed(Some(later)));
        assert!(!handoff.resumed(Some(later)));
        assert!(!handoff.defers_idle(later, now, false));
        assert!(matches!(handoff, LanHandoff::Normal));
    }

    #[test]
    fn aborted_association_without_a_secondary_still_needs_new_lan_traffic() {
        let before = Instant::now();
        let abort = before + Duration::from_secs(1);
        let mut failed = LanHandoff::Displaced;
        assert!(!failed.resumed(Some(before)));
        failed.secondary_ended(abort);
        assert!(failed.defers_idle(abort, before, false));
        assert!(!failed.resumed(Some(abort)));
        failed.secondary_ended(abort + Duration::from_secs(10));
        assert!(!failed.defers_idle(abort + RESTORE_GRACE, before, false));
        assert!(failed.resumed(Some(abort + Duration::from_secs(1))));
        let mut wired = LanHandoff::Normal;
        wired.secondary_ended(abort);
        assert!(!wired.defers_idle(abort, before, false));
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
