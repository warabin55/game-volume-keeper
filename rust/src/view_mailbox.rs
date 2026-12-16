//! Bounded latest-view handoff. The hidden startup UI must see READY before COMMIT.
use std::{
    cell::{Cell, RefCell},
    sync::{
        Arc, Condvar, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
        mpsc::{RecvTimeoutError, TryRecvError},
    },
    time::{Duration, Instant},
};

use crate::engine::View;

#[derive(Default)]
struct Slots {
    ready: Option<View>,
    latest: Option<View>,
    activated: bool,
}
impl Slots {
    fn take(&mut self) -> Option<View> {
        self.ready.take().or_else(|| self.latest.take())
    }
}

#[derive(Default)]
struct Shared {
    slots: Mutex<Slots>,
    changed: Condvar,
    sender_closed: AtomicBool,
    receiver_closed: AtomicBool,
}

pub(crate) struct ViewSender(Arc<Shared>, Cell<bool>, RefCell<Option<View>>);
pub(crate) struct ViewReceiver(Arc<Shared>);

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Publish {
    Published,
    Busy,
    Closed,
}

pub(crate) fn mailbox() -> (ViewSender, ViewReceiver) {
    let shared = Arc::new(Shared::default());
    (
        ViewSender(shared.clone(), Cell::new(false), RefCell::new(None)),
        ViewReceiver(shared),
    )
}

impl ViewSender {
    pub(crate) fn has_pending_ready(&self) -> bool {
        self.2.borrow().is_some()
    }

    pub(crate) fn publish(&self, view: &View) -> Publish {
        if self.0.receiver_closed.load(Ordering::Acquire) {
            return Publish::Closed;
        }
        if view.healthy && !view.activated && !self.1.replace(true) {
            *self.2.borrow_mut() = Some(view.clone());
        }
        let value = view.clone();
        let mut slots = match self.0.slots.try_lock() {
            Ok(slots) => slots,
            Err(TryLockError::WouldBlock) => return Publish::Busy,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if self.0.receiver_closed.load(Ordering::Acquire) {
            return Publish::Closed;
        }
        if slots.activated && !value.activated {
            return Publish::Published;
        }
        slots.activated |= value.activated;
        let ready = self.2.borrow_mut().take();
        let discarded = if let Some(ready) = ready {
            let same = ready == value;
            slots.ready = Some(ready);
            if same {
                slots.latest.take()
            } else {
                slots.latest.replace(value)
            }
        } else {
            slots.latest.replace(value)
        };
        drop(slots);
        self.0.changed.notify_one();
        drop(discarded);
        Publish::Published
    }
}

impl Drop for ViewSender {
    fn drop(&mut self) {
        self.0.sender_closed.store(true, Ordering::Release);
        self.0.changed.notify_one();
    }
}

impl ViewReceiver {
    pub(crate) fn try_recv(&self) -> Result<View, TryRecvError> {
        let mut slots = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.take().ok_or_else(|| {
            if self.0.sender_closed.load(Ordering::Acquire) {
                TryRecvError::Disconnected
            } else {
                TryRecvError::Empty
            }
        })
    }

    pub(crate) fn recv_timeout(&self, timeout: Duration) -> Result<View, RecvTimeoutError> {
        let start = Instant::now();
        let mut slots = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(view) = slots.take() {
                return Ok(view);
            }
            if self.0.sender_closed.load(Ordering::Acquire) {
                return Err(RecvTimeoutError::Disconnected);
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return Err(RecvTimeoutError::Timeout);
            }
            (slots, _) = self
                .0
                .changed
                .wait_timeout(slots, remaining)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for ViewReceiver {
    fn drop(&mut self) {
        self.0.receiver_closed.store(true, Ordering::Release);
        let drained = std::mem::take(&mut *self.0.slots.lock().unwrap_or_else(|e| e.into_inner()));
        drop(drained);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(n: usize, healthy: bool, activated: bool) -> View {
        View {
            status: n.to_string(),
            healthy,
            activated,
            ..View::default()
        }
    }

    #[test]
    fn paused_normal_receiver_retains_only_latest() {
        let (tx, rx) = mailbox();
        for n in 0..10_000 {
            assert_eq!(tx.publish(&view(n, true, true)), Publish::Published);
        }
        assert_eq!(rx.try_recv().unwrap().status, "9999");
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
    }

    #[test]
    fn preserves_first_ready_ahead_of_latest_activation() {
        let (tx, rx) = mailbox();
        tx.publish(&view(0, false, false));
        tx.publish(&view(1, true, false));
        tx.publish(&view(2, false, false));
        tx.publish(&view(3, false, true));
        tx.publish(&view(4, true, false));
        let ready = rx.recv_timeout(Duration::ZERO).unwrap();
        assert_eq!(ready.status, "1");
        assert!(ready.healthy && !ready.activated);
        let active = rx.recv_timeout(Duration::ZERO).unwrap();
        assert_eq!(active.status, "3");
        assert!(!active.healthy && active.activated);
        assert_eq!(
            rx.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Timeout)
        );
    }

    #[test]
    fn contention_cannot_erase_first_ready_edge() {
        let (tx, rx) = mailbox();
        let guard = rx.0.slots.lock().unwrap();
        assert_eq!(tx.publish(&view(1, true, false)), Publish::Busy);
        assert!(tx.has_pending_ready());
        drop(guard);
        assert_eq!(tx.publish(&view(2, false, false)), Publish::Published);
        assert!(!tx.has_pending_ready());
        assert_eq!(rx.try_recv(), Ok(view(1, true, false)));
        assert_eq!(rx.try_recv(), Ok(view(2, false, false)));
    }

    #[test]
    fn contention_retries_and_disconnect_drains_in_order() {
        let (tx, rx) = mailbox();
        let (other_tx, other_rx) = mailbox();
        let guard = rx.0.slots.lock().unwrap();
        let next = view(42, true, true);
        assert_eq!(tx.publish(&next), Publish::Busy);
        drop(guard);
        assert_eq!(tx.publish(&next), Publish::Published);
        drop(tx);
        assert_eq!(rx.try_recv(), Ok(next.clone()));
        assert_eq!(
            rx.recv_timeout(Duration::ZERO),
            Err(RecvTimeoutError::Disconnected)
        );
        assert_eq!(other_rx.try_recv(), Err(TryRecvError::Empty));
        drop(other_rx);
        assert_eq!(other_tx.publish(&next), Publish::Closed);
    }
}
