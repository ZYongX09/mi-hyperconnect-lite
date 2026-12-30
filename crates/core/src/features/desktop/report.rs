//! Fixed categories only. A teardown problem must not replace the negotiation result.
use super::Outcome;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reception {
    Listening,
    LanAccepted,
    DirectAccepted,
    DirectJoining,
    DirectAttached,
    LanReady,
    DirectReady,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DeviceSync {
    #[default]
    NotSeen,
    Requested,
    Authenticated,
    Accepted,
    Sent,
    Replied,
    Confirmed,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenClose {
    NotRequired,
    Sent,
    ChannelClosed,
    Failed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Retirement {
    NotRequired,
    Confirmed,
    SessionEnded,
    QueueClosed,
    QueueTimeout,
    AckLost,
    AckTimeout,
    ReleaseFailed,
    ReleaseTimeout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub outcome: Outcome,
    pub reception: Option<Reception>,
    pub sync: DeviceSync,
    pub close: ScreenClose,
    pub retirement: Retirement,
    pub restore_unconfirmed: bool,
}

impl From<Outcome> for Report {
    fn from(outcome: Outcome) -> Self {
        Self {
            outcome,
            reception: None,
            sync: DeviceSync::NotSeen,
            close: ScreenClose::NotRequired,
            retirement: Retirement::NotRequired,
            restore_unconfirmed: false,
        }
    }
}

impl Report {
    pub fn cleanup_unconfirmed(&self) -> bool {
        !matches!(self.close, ScreenClose::NotRequired | ScreenClose::Sent)
            || !matches!(
                self.retirement,
                Retirement::NotRequired | Retirement::Confirmed
            )
            || self.restore_unconfirmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::desktop::Offer;
    use crate::protocol::messages::mirror::desktop::MediaParameters;

    #[test]
    fn failures_remain_independent_and_the_report_is_bounded() {
        let query = Outcome::WfdQuery {
            media_parameters: MediaParameters::NonEmpty,
            offer: Offer::default(),
        };
        for outcome in [
            Outcome::PermissionDenied,
            Outcome::NoResponse,
            Outcome::Displayed,
            query,
        ] {
            let mut report = Report::from(outcome);
            assert!(!report.cleanup_unconfirmed());
            report.reception = Some(Reception::DirectReady);
            report.sync = DeviceSync::Authenticated;
            report.close = ScreenClose::ChannelClosed;
            assert!(report.cleanup_unconfirmed());
            report.retirement = Retirement::ReleaseTimeout;
            report.restore_unconfirmed = true;
            let bytes = serde_json::to_vec(&report).unwrap();
            assert!(bytes.len() < 512);
            assert_eq!(serde_json::from_slice::<Report>(&bytes).unwrap(), report);
            assert_eq!(report.outcome, outcome);
        }
    }
}
