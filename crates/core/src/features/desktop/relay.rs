//! Optional response to a fresh, phone-initiated app handoff, not a generic CAST greeting.
use super::{Control, DeviceSync, Outcome, RelayStatus, SyncDetails, SyncFrame};
use crate::protocol::messages::mirror::{
    desktop::{AppRelay, ControlKind, RelayPrepare, relay_prepare},
    open_mirror_from_send_app,
};
use tokio::{
    sync::{oneshot, watch},
    time::{Duration, Instant, timeout_at},
};

type Receipt = oneshot::Receiver<crate::Result<()>>;
type SendFrame<'a> = dyn Fn(&[u8]) -> crate::Result<Receipt> + Sync + 'a;

pub(super) struct Target<'a> {
    pub updates: watch::Receiver<(DeviceSync, SyncDetails)>,
    pub send: &'a SendFrame<'a>,
}

enum Pending {
    Acknowledge {
        app: AppRelay,
        attempt: u8,
    },
    Open {
        attempt: u8,
        ack: Receipt,
        deadline: Instant,
    },
}

pub(super) struct Responder<'a> {
    target: Option<Target<'a>>,
    pending: Option<Pending>,
}

impl<'a> Responder<'a> {
    pub fn new(target: Option<Target<'a>>) -> Self {
        Self {
            target,
            pending: None,
        }
    }

    pub fn observe(
        &mut self,
        control: &mut Control,
        kind: ControlKind,
        payload: &[u8],
    ) -> Result<(), Outcome> {
        if kind == ControlKind::AppLocked {
            return Err(Outcome::AppLocked);
        }
        if self.target.is_some() && kind == ControlKind::PhoneTimeout {
            return Err(Outcome::RelayEnded);
        }
        if kind != ControlKind::HandoffPrepare || control.created {
            return Ok(());
        }
        if control.trace.relay.is_some() {
            if self.target.is_some() {
                return Err(Outcome::RelayEnded);
            }
            return Ok(());
        }
        let status = match relay_prepare(payload) {
            Err(_) => RelayStatus::Invalid,
            Ok(RelayPrepare::MissingType) => RelayStatus::MissingType,
            Ok(RelayPrepare::OtherType) => RelayStatus::OtherType,
            Ok(RelayPrepare::MissingSession) => RelayStatus::NoSession,
            Ok(RelayPrepare::App(_)) if self.target.is_none() => RelayStatus::App,
            Ok(RelayPrepare::App(app))
                if control.incoming
                    && !control.waiting
                    && control.trace.first == Some(ControlKind::HandoffPrepare) =>
            {
                let attempt = self
                    .target
                    .as_ref()
                    .ok_or(Outcome::RelayEnded)?
                    .updates
                    .borrow()
                    .1
                    .attempts
                    .max(1);
                self.pending = Some(Pending::Acknowledge { app, attempt });
                RelayStatus::WaitSync
            }
            Ok(RelayPrepare::App(_)) => RelayStatus::Blocked,
        };
        control.trace.relay = Some(status);
        Ok(())
    }

    pub fn cancel(&mut self, control: &mut Control) {
        if self.pending.take().is_some() && control.trace.relay == Some(RelayStatus::WaitSync) {
            control.trace.relay = Some(RelayStatus::Blocked);
        }
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    // Yield before each enqueue so queued control frames, cancellation and route
    // changes are polled first, including between the acknowledgement and OPEN.
    pub async fn ready(&mut self) -> Result<(), Outcome> {
        let target = self.target.as_mut().ok_or(Outcome::RelayEnded)?;
        tokio::task::yield_now().await;
        match self.pending.as_mut() {
            Some(Pending::Acknowledge { attempt, .. }) => {
                let _ready = target
                    .updates
                    .wait_for(|(stage, details)| {
                        details.attempts > *attempt
                            || matches!(
                                stage,
                                DeviceSync::Replied | DeviceSync::Confirmed | DeviceSync::Rejected
                            )
                    })
                    .await
                    .map_err(|_| Outcome::ChannelClosed)?;
            }
            Some(Pending::Open { ack, deadline, .. }) => {
                // Poll the acknowledgement last: resuming after a control message must
                // never poll an already consumed oneshot a second time.
                if !matches!(timeout_at(*deadline, ack).await, Ok(Ok(Ok(())))) {
                    return Err(Outcome::RelayFailed);
                }
            }
            None => return Err(Outcome::RelayEnded),
        }
        Ok(())
    }

    pub fn enqueue(&mut self, control: &mut Control) -> Result<(), Outcome> {
        let target = self.target.as_ref().ok_or(Outcome::RelayEnded)?;
        let (stage, details) = *target.updates.borrow();
        if !matches!(stage, DeviceSync::Replied | DeviceSync::Confirmed)
            || !matches!(details.frame, Some(SyncFrame::Networking | SyncFrame::Sdk))
            || details.rejection.is_some()
            || details.attempts == 0
            || details.attempts == u8::MAX
            || !control.incoming
            || control.created
            || control.waiting
        {
            self.cancel(control);
            return Err(Outcome::RelayEnded);
        }
        match self.pending.take() {
            Some(Pending::Acknowledge { app, attempt }) if attempt == details.attempts => {
                let Ok(ack) = (target.send)(&app.acknowledgement()) else {
                    control.trace.relay = Some(RelayStatus::SendFailed);
                    return Err(Outcome::RelayFailed);
                };
                self.pending = Some(Pending::Open {
                    attempt: details.attempts,
                    ack,
                    deadline: Instant::now() + Duration::from_secs(1),
                });
                control.trace.relay = Some(RelayStatus::AckQueued);
            }
            Some(Pending::Open { attempt, .. }) if attempt == details.attempts => {
                let sent = (target.send)(&open_mirror_from_send_app())
                    .map_err(|_| Outcome::RelayFailed)?;
                drop(sent);
                control.trace.relay = Some(RelayStatus::OpenQueued);
            }
            _ => return Err(Outcome::RelayEnded),
        }
        Ok(())
    }
}
