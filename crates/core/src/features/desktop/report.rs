//! Fixed categories only. A teardown problem must not replace the negotiation result.
use super::Outcome;
use crate::protocol::messages::mirror::desktop::ControlKind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RelayStatus {
    App,
    Zero,
    ZeroNoId,
    Two,
    TwoNoId,
    MainWait,
    MainBlocked,
    MainQueued,
    MainFailed,
    OtherType,
    MissingType,
    NoSession,
    Invalid,
    WaitSync,
    Blocked,
    AckQueued,
    OpenQueued,
    SendFailed,
}

/// Only pre-creation categories cross IPC, never payloads or peer-supplied numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlTrace {
    pub first: Option<ControlKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayStatus>,
    seen: u32,
}

impl ControlTrace {
    pub(super) fn observe(&mut self, kind: ControlKind) {
        self.first.get_or_insert(kind);
        self.seen |= 1 << (kind as u8);
    }

    pub fn contains(self, kind: ControlKind) -> bool {
        self.seen & (1 << (kind as u8)) != 0
    }

    pub fn kinds(self) -> impl Iterator<Item = ControlKind> {
        use ControlKind::*;
        let categories = [
            Handshake,
            MainScreen,
            OtherScreen,
            Prepare,
            Size,
            Receipt,
            SubscreenUpdate,
            ScreenUpdate,
            UnknownConfig,
            Permission,
            Protection,
            ProtectionOff,
            Disconnect,
            NetworkState,
            P2pState,
            Status,
            PhoneInfo,
            Simple,
            PhoneTimeout,
            WifiStatus,
            HandoffPrepare,
            ScreenButton,
            ScreenCommand,
            Relay,
            FunctionStatus,
            Broadcast,
            Other,
            AppLocked,
            RelayState,
            SyncReply,
            HandoffReply,
        ];
        const {
            assert!((HandoffReply as u8) < 32);
        }
        categories
            .into_iter()
            .filter(move |&kind| self.contains(kind))
    }
}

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
pub enum SyncMedium {
    Omitted,
    Direct,
    Wlan,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncRejection {
    Binding,
    Service,
    MissingTrust,
    TrustMismatch,
    Medium,
    EmptyUpgrade,
    Upgrade,
    PeerAck,
    InvalidDeviceMessage,
    PeerStatus,
    DeviceIdentity,
    DeviceCapability,
    Framing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncFrame {
    Networking,
    Sdk,
    WrongLink,
    NotReady,
    Plaintext,
    BadNetworkFrame,
    BadSdkFrame,
    OtherModule,
    UnknownMessage,
    SendFailed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncDetails {
    pub attempts: u8,
    pub medium: Option<SyncMedium>,
    pub rejection: Option<SyncRejection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<SyncFrame>,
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
    #[serde(default)]
    pub sync_details: SyncDetails,
    #[serde(default)]
    pub controls: ControlTrace,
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
            sync_details: SyncDetails::default(),
            controls: ControlTrace::default(),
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
            report.reception = Some(Reception::DirectAttached);
            report.sync = DeviceSync::Authenticated;
            report.sync_details = SyncDetails {
                attempts: u8::MAX,
                medium: Some(SyncMedium::Omitted),
                rejection: Some(SyncRejection::InvalidDeviceMessage),
                frame: Some(SyncFrame::BadNetworkFrame),
            };
            report.controls.relay = Some(RelayStatus::MissingType);
            report.controls.observe(ControlKind::SubscreenUpdate);
            report.controls.observe(ControlKind::HandoffReply);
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
