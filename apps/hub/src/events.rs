//! The hub's live events ([`HubEvent`]): suggestions made and decided, tasks
//! changed by the hub's writes or by a sync pass, outbox writes finished.
//! Served as Server-Sent Events on `GET /v1/events`.
//!
//! Events carry ids and an account, never content, so each subscriber only
//! gets the events of accounts its token may read. A subscriber that falls
//! more than [`CAPACITY`] events behind gets one `resync` event instead of
//! the ones it missed.

use std::sync::Arc;

use lifehub_core::api::HubEvent;
use tokio::sync::{broadcast, watch};

/// Events buffered per subscriber before it counts as lagging.
pub const CAPACITY: usize = 256;

#[derive(Clone)]
pub struct Bus {
    tx: broadcast::Sender<HubEvent>,
    /// Set at shutdown, so open streams end and the server can stop.
    closed: Arc<watch::Sender<bool>>,
}

impl Default for Bus {
    fn default() -> Self {
        Self {
            tx: broadcast::channel(CAPACITY).0,
            closed: Arc::new(watch::channel(false).0),
        }
    }
}

impl Bus {
    /// Sends to every current subscriber; without any, the event is dropped.
    pub fn emit(&self, event: HubEvent) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> Subscription {
        Subscription {
            rx: self.tx.subscribe(),
            closed: self.closed.subscribe(),
        }
    }

    /// Ends every open subscription.
    pub fn close(&self) {
        self.closed.send_replace(true);
    }
}

pub struct Subscription {
    rx: broadcast::Receiver<HubEvent>,
    closed: watch::Receiver<bool>,
}

impl Subscription {
    /// The next event, [`HubEvent::Resync`] after a lag, or None once the
    /// bus is closed.
    pub async fn next(&mut self) -> Option<HubEvent> {
        if *self.closed.borrow() {
            return None;
        }
        tokio::select! {
            _ = self.closed.wait_for(|c| *c) => None,
            r = self.rx.recv() => match r {
                Ok(e) => Some(e),
                Err(broadcast::error::RecvError::Lagged(_)) => Some(HubEvent::Resync),
                Err(broadcast::error::RecvError::Closed) => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(n: usize) -> HubEvent {
        HubEvent::TaskChanged {
            account: "personal".into(),
            database: format!("notion:personal:{n}"),
            task: None,
        }
    }

    #[tokio::test]
    async fn a_lagging_subscriber_gets_resync_and_carries_on() {
        let bus = Bus::default();
        let mut sub = bus.subscribe();
        for n in 0..CAPACITY + 5 {
            bus.emit(changed(n));
        }
        assert_eq!(sub.next().await, Some(HubEvent::Resync));
        assert!(matches!(
            sub.next().await,
            Some(HubEvent::TaskChanged { .. })
        ));
        bus.close();
        assert_eq!(sub.next().await, None);
    }
}
