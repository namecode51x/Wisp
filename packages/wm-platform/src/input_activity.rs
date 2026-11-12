//! Tracking of recent user input.
//!
//! Animations run on the WM's state-machine thread, which means every frame
//! they advance is a frame in which queued platform events wait. This module
//! gives animations a cheap way to notice that new input arrived (one
//! relaxed atomic load per frame) so they can land immediately instead of
//! making the user wait out the rest of a transition.

use std::sync::atomic::{AtomicU64, Ordering};

/// Counter incremented once per *actionable* input event.
///
/// A monotonic counter is used instead of a timestamp so the check needs no
/// clock read and cannot be skewed by wall-clock adjustments.
static INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Marks that actionable user input has been received.
///
/// Only events that mean the user is actively interacting should call this:
/// key presses (not releases) and mouse button changes (not movement).
/// Releasing the shortcut right after switching workspaces, or moving the
/// mouse by a pixel while a slide is running, used to abort the animation
/// mid-flight and read as "the animation sometimes doesn't play".
///
/// Cheap enough to call from the low-level input hooks: one relaxed atomic
/// increment and no allocation.
#[inline]
pub fn note_input_activity() {
  INPUT_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// Gets the current input epoch.
///
/// Sample it when an animation starts and compare it on every frame; any
/// difference means input arrived while the animation was running.
#[inline]
pub fn input_epoch() -> u64 {
  INPUT_EPOCH.load(Ordering::Relaxed)
}
