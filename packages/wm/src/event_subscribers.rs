//! Shared counter of active IPC event subscribers.
//!
//! Emitting a WM event requires building container DTOs (cloning ids,
//! titles, process names, and recursively walking descendants). That work is
//! pure overhead while no client is subscribed to events, which is the
//! common case when no status bar is running. Sharing this counter lets the
//! WM skip building DTOs entirely when nobody is listening.
//!
//! The counter is shared between the WM state (which reads it) and the IPC
//! server (which updates it as `sub`scriptions come and go).

use std::sync::{
  atomic::{AtomicUsize, Ordering},
  Arc,
};

/// A cheap, cloneable, atomically-updated subscriber counter.
#[derive(Clone, Default)]
pub struct EventSubscribers {
  count: Arc<AtomicUsize>,
}

impl EventSubscribers {
  pub fn new() -> Self {
    Self::default()
  }

  /// Whether at least one client is currently subscribed to WM events.
  ///
  /// Uses `Relaxed` ordering: the counter only gates a best-effort
  /// optimization, so a momentary stale read is harmless (events are
  /// dropped anyway when there are no subscribers).
  pub fn any(&self) -> bool {
    self.count.load(Ordering::Relaxed) > 0
  }

  /// Registers a new subscriber and returns a guard that deregisters it on
  /// drop. The guard must be kept alive for as long as the subscription is
  /// active.
  pub fn register(&self) -> EventSubscriberGuard {
    self.count.fetch_add(1, Ordering::Relaxed);

    EventSubscriberGuard {
      count: Arc::clone(&self.count),
    }
  }
}

/// Deregisters an event subscriber when dropped.
pub struct EventSubscriberGuard {
  count: Arc<AtomicUsize>,
}

impl Drop for EventSubscriberGuard {
  fn drop(&mut self) {
    self.count.fetch_sub(1, Ordering::Relaxed);
  }
}

#[cfg(test)]
mod tests {
  use super::EventSubscribers;

  #[test]
  fn tracks_active_subscribers() {
    let subscribers = EventSubscribers::new();
    assert!(!subscribers.any());

    let guard = subscribers.register();
    assert!(subscribers.any());

    drop(guard);
    assert!(!subscribers.any());
  }

  #[test]
  fn counts_multiple_subscribers() {
    let subscribers = EventSubscribers::new();

    let first = subscribers.register();
    let second = subscribers.register();

    drop(first);
    assert!(subscribers.any());

    drop(second);
    assert!(!subscribers.any());
  }
}
