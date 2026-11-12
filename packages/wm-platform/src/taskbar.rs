//! Deferred taskbar-button updates.
//!
//! `ITaskbarList::AddTab`/`DeleteTab` are synchronous shell COM calls that
//! cost tens of milliseconds each (the measured cost was ~67ms per workspace
//! switch on a three-window workspace). They don't change what is drawn on
//! screen, only which buttons the taskbar shows, so they don't belong on the
//! path the user is waiting on while a transition plays.
//!
//! Updates are handed to a single background thread. It applies the latest
//! requested state per window, so a burst of requests (e.g. flipping between
//! two workspaces) collapses into one COM call per window instead of one per
//! request, and the main thread never blocks on the shell.

#[cfg(target_os = "windows")]
use std::collections::HashMap;
#[cfg(target_os = "windows")]
use std::sync::mpsc::{channel, Receiver, Sender};
#[cfg(target_os = "windows")]
use std::sync::OnceLock;
#[cfg(target_os = "windows")]
use std::thread;

use crate::NativeWindow;
#[cfg(target_os = "windows")]
use crate::NativeWindowWindowsExt;

/// Queue of `(window handle, should be visible)` updates.
#[cfg(target_os = "windows")]
static QUEUE: OnceLock<Sender<(isize, bool)>> = OnceLock::new();

/// Requests that a window's taskbar button be added or removed without
/// blocking the caller.
///
/// Requests for the same window are coalesced, so only the most recent state
/// is applied. Windows that no longer exist when the request is processed are
/// skipped.
///
/// # Platform-specific
///
/// This is a no-op on platforms other than Windows.
pub fn set_taskbar_visibility_deferred(window: &NativeWindow, visible: bool) {
  #[cfg(target_os = "windows")]
  {
    let sender = QUEUE.get_or_init(|| {
      let (sender, receiver) = channel::<(isize, bool)>();

      let spawned = thread::Builder::new()
        .name("wisp-taskbar".to_string())
        .spawn(move || drain_queue(&receiver));

      if let Err(err) = spawned {
        tracing::warn!("Failed to spawn taskbar worker: {err}");
      }

      sender
    });

    // The worker only goes away when the process is shutting down, at which
    // point dropping the update is fine.
    let _ = sender.send((window.id().0, visible));
  }

  #[cfg(not(target_os = "windows"))]
  {
    let _ = (window, visible);
  }
}

/// Applies queued taskbar updates until the sending side is dropped.
#[cfg(target_os = "windows")]
fn drain_queue(receiver: &Receiver<(isize, bool)>) {
  let mut pending: HashMap<isize, bool> = HashMap::new();

  while let Ok((handle, visible)) = receiver.recv() {
    pending.insert(handle, visible);

    // Coalesce everything that arrived while the previous batch was being
    // applied. Only the latest state per window can be observed.
    while let Ok((handle, visible)) = receiver.try_recv() {
      pending.insert(handle, visible);
    }

    for (handle, visible) in pending.drain() {
      let window = NativeWindow::from_handle(handle);

      if !window.is_valid() {
        continue;
      }

      if let Err(err) = window.set_taskbar_visibility(visible) {
        tracing::debug!("Deferred taskbar update failed: {err}");
      }
    }
  }
}
