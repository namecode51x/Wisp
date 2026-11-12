//! Shared animation primitives for workspace switching and layout
//! reflows.
//!
//! Animates window frames with eased pacing at 60fps with batched window
//! position updates.
//!
//! Used by workspace switches (Hyprland-like slide of every window
//! between layout frames) and by layout changes (windows gliding to their
//! new position on `move`/`resize` commands).

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(target_os = "windows")]
use std::sync::OnceLock;
#[cfg(target_os = "windows")]
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "windows")]
use wm_platform::HighResolutionTimer;
use wm_platform::{NativeWindow, Rect};
#[cfg(target_os = "windows")]
use wm_platform::{
  NativeWindowWindowsExt, WindowZOrder, SWP_ASYNCWINDOWPOS,
  SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOZORDER,
};

// ---------------------------------------------------------------------------
// Primitives
// ---------------------------------------------------------------------------

/// Hyprland-style ease-out-cubic: decisive start, graceful landing.
///
/// Snappy without the harsh snap of expo or the sluggish ends of
/// cubic in-out.
pub fn ease_out_cubic(progress: f64) -> f64 {
  1.0 - (1.0 - progress).powi(3)
}

/// Interpolates every edge of a rectangle between two animation frames.
#[allow(clippy::cast_possible_truncation)]
pub fn interpolate_rect(start: &Rect, end: &Rect, progress: f64) -> Rect {
  let interpolate = |from: i32, to: i32| {
    (f64::from(from) + (f64::from(to) - f64::from(from)) * progress)
      .round() as i32
  };

  Rect::from_ltrb(
    interpolate(start.left, end.left),
    interpolate(start.top, end.top),
    interpolate(start.right, end.right),
    interpolate(start.bottom, end.bottom),
  )
}

// ---------------------------------------------------------------------------
// Animation cooldown
// ---------------------------------------------------------------------------

/// Monotonic time (ms) at which the most recent animation finished.
///
/// Shared by every animation type (workspace slides + layout reflows) so
/// that an animation that just finished suppresses the next one that
/// follows within the cooldown. Rapid-fire commands (e.g. a held-down
/// `alt+shift+left`) then apply instantly instead of stacking up
/// serialized 150ms animations.
#[cfg(target_os = "windows")]
static LAST_ANIMATION_END_MS: AtomicU64 = AtomicU64::new(0);

/// Cooldown (ms) requested by the most recent animation.
///
/// The cooldown matches the duration of the animation that just ran instead
/// of the longest animation in the config. A 150ms window glide therefore
/// stops suppressing further glides after 150ms rather than after a 200ms
/// workspace slide's cooldown, while a slide still protects its own length
/// from a layout animation stacking on top of it in the follow-up sync.
#[cfg(target_os = "windows")]
static LAST_ANIMATION_COOLDOWN_MS: AtomicU64 = AtomicU64::new(0);

/// Monotonic reference point for animation timing.
///
/// Cooldowns must not use the wall clock: an NTP correction or a manual
/// system-time change would otherwise suppress animations for an arbitrary
/// duration (or let them stack up).
#[cfg(target_os = "windows")]
fn monotonic_start() -> Instant {
  static START: OnceLock<Instant> = OnceLock::new();

  *START.get_or_init(Instant::now)
}

/// Milliseconds elapsed on the process' monotonic clock.
#[cfg(target_os = "windows")]
fn now_animation_ms() -> u64 {
  u64::try_from(monotonic_start().elapsed().as_millis())
    .unwrap_or(u64::MAX)
}

/// Marks the moment an animation of the given duration finished, starting
/// the shared cooldown.
#[cfg(target_os = "windows")]
pub fn mark_animation_finished(cooldown: Duration) {
  let cooldown_ms =
    u64::try_from(cooldown.as_millis()).unwrap_or(u64::MAX);

  LAST_ANIMATION_COOLDOWN_MS.store(cooldown_ms, Ordering::Relaxed);
  LAST_ANIMATION_END_MS.store(now_animation_ms(), Ordering::Relaxed);
}

/// Whether the cooldown after a recent animation is still active.
///
/// While active, callers should apply their change instantly rather than
/// animating. Returns `false` (animations allowed) if no animation has
/// ever run.
#[cfg(target_os = "windows")]
pub fn is_cooldown_active() -> bool {
  let last_end_ms = LAST_ANIMATION_END_MS.load(Ordering::Relaxed);

  // `0` means that no animation has finished yet.
  if last_end_ms == 0 {
    return false;
  }

  let cooldown_ms = LAST_ANIMATION_COOLDOWN_MS.load(Ordering::Relaxed);
  let since_end_ms = now_animation_ms().saturating_sub(last_end_ms);

  since_end_ms < cooldown_ms
}

// ---------------------------------------------------------------------------
// Workspace switching
// ---------------------------------------------------------------------------

/// A single window's animation track: (`window`, `start`, `end`).
pub type SlideTrack<'a> = (&'a NativeWindow, &'a Rect, &'a Rect);

/// Advances all tracks through the same eased timeline at 60fps.
///
/// Each frame moves atomically (batched on Windows, sequential
/// fallback otherwise). Late frames advance progress instead of
/// accumulating debt, so animation stays smooth under load.
///
/// On non-Windows platforms this snaps to the end frames.
pub fn run_batched_animation(
  tracks: &[SlideTrack],
  duration: Duration,
) -> anyhow::Result<()> {
  if tracks.is_empty() {
    return Ok(());
  }

  #[cfg(not(target_os = "windows"))]
  {
    let _ = duration;
    // No compositor-level batching available; callers position via
    // their normal sync path.
    return Ok(());
  }

  #[cfg(target_os = "windows")]
  {
    const FRAME_INTERVAL: Duration = Duration::from_micros(16_666);

    // Raise timer resolution so frame sleeps don't overshoot. Without
    // this, Windows' 15.6ms granularity can stretch a 150ms animation
    // past 300ms (reads as input lag, worse on Win10).
    let _timer_guard = HighResolutionTimer::acquire();

    let start_time = Instant::now();
    let mut next_frame = start_time;
    let mut frame_count: u32 = 0;

    // Snapshot of the input epoch. Any keyboard/mouse event during the
    // animation ends the slide within one frame (see the loop below), so
    // input never waits behind the rest of a transition.
    let input_epoch_at_start = wm_platform::input_epoch();
    let mut was_interrupted = false;

    // Frame cost statistics. A single blocking `DeferWindowPos` (e.g. on a
    // window whose app stopped pumping messages) shows up here as a
    // multi-hundred-millisecond frame.
    let mut move_time_total_ms: u128 = 0;
    let mut move_time_max_ms: u128 = 0;

    // Reused across frames to avoid a per-frame heap allocation.
    let mut frames: Vec<Rect> = Vec::with_capacity(tracks.len());
    let mut changed: Vec<usize> = Vec::with_capacity(tracks.len());

    // Last frame actually issued per track. The eased tail of the curve
    // moves windows by less than a pixel, so consecutive frames often
    // round to the same rect; re-issuing them only costs a round-trip.
    let mut last_sent: Vec<Option<Rect>> = vec![None; tracks.len()];

    loop {
      // New input always wins over the remainder of the animation: finish
      // the frame in flight and let the caller land every window on its
      // target rect below. Without this, a switch followed by another
      // keypress reads as the WM being stuck for the rest of the slide.
      if wm_platform::input_epoch() != input_epoch_at_start {
        was_interrupted = true;
        break;
      }

      let elapsed = start_time.elapsed();
      if elapsed >= duration {
        break;
      }

      let progress =
        (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0);

      let move_start = Instant::now();
      move_tracks(
        tracks,
        ease_out_cubic(progress),
        &mut frames,
        &mut changed,
        &mut last_sent,
        true,
      )?;

      let move_ms = move_start.elapsed().as_millis();
      move_time_total_ms += move_ms;
      move_time_max_ms = move_time_max_ms.max(move_ms);

      frame_count += 1;

      // Pace to the next 60fps deadline. If a frame ran long, reset
      // the deadline instead of trying to catch up.
      next_frame += FRAME_INTERVAL;
      let now = Instant::now();
      if next_frame > now {
        thread::sleep(next_frame - now);
      } else {
        next_frame = now;
      }
    }

    // Final frame: exhaustive (every track whose last issued frame differs
    // from its target is re-issued) but posted asynchronously. Waiting on
    // every owner thread here is what turned one busy app into a
    // multi-hundred-millisecond freeze at the end of the animation, which
    // is exactly the stutter this loop is meant to avoid. Posted moves are
    // delivered in order, so each window still lands on its exact target.
    move_tracks(
      tracks,
      1.0,
      &mut frames,
      &mut changed,
      &mut last_sent,
      true,
    )?;

    // Start the shared cooldown so a follow-up sync doesn't stack a
    // second animation right on top of this one.
    //
    // An animation that was interrupted by input already landed every
    // window on its target instantly, so the cooldown only covers the
    // time it actually ran. Charging the full configured duration would
    // suppress the next legitimate animation (e.g. a rapid follow-up
    // switch) for no visual benefit.
    let cooldown = if was_interrupted {
      start_time.elapsed()
    } else {
      duration
    };
    mark_animation_finished(cooldown);

    if frame_count > 0 {
      crate::prof::record_ms("anim_move_max", move_time_max_ms);
      crate::prof::record_ms(
        "anim_move_avg",
        move_time_total_ms / u128::from(frame_count),
      );
    }

    tracing::debug!(
      "Animation took {}ms across {} frames{}.",
      start_time.elapsed().as_millis(),
      frame_count,
      if was_interrupted {
        " (interrupted by input)"
      } else {
        ""
      }
    );

    Ok(())
  }
}

// ---------------------------------------------------------------------------
// Frame painters (Windows)
// ---------------------------------------------------------------------------

/// Moves every track to its interpolated frame.
///
/// Prefers a single batched `DeferWindowPos` update; falls back to
/// individual moves if batching fails.
#[cfg(target_os = "windows")]
fn move_tracks(
  tracks: &[SlideTrack],
  eased_progress: f64,
  frames: &mut Vec<Rect>,
  changed: &mut Vec<usize>,
  last_sent: &mut Vec<Option<Rect>>,
  use_async: bool,
) -> anyhow::Result<()> {
  last_sent.resize(tracks.len(), None);

  // Reuse the caller's buffers instead of allocating new ones per frame.
  frames.clear();
  changed.clear();

  for (idx, (_, start, end)) in tracks.iter().enumerate() {
    let frame = interpolate_rect(start, end, eased_progress);

    if last_sent[idx].as_ref() == Some(&frame) {
      continue;
    }

    last_sent[idx] = Some(frame.clone());
    frames.push(frame);
    changed.push(idx);
  }

  if frames.is_empty() {
    return Ok(());
  }

  let entries: Vec<(&NativeWindow, &Rect)> = changed
    .iter()
    .zip(frames.iter())
    .map(|(idx, frame)| (tracks[*idx].0, frame))
    .collect();

  let batch_result = if use_async {
    NativeWindow::set_window_pos_batch_async(&entries)
  } else {
    NativeWindow::set_window_pos_batch(&entries)
  };

  if batch_result.is_err() {
    let mut position_flags =
      SWP_NOACTIVATE | SWP_NOSENDCHANGING | SWP_NOZORDER;

    if use_async {
      position_flags |= SWP_ASYNCWINDOWPOS;
    }

    // Best-effort: one unmovable window (e.g. a protected dialog
    // rejecting `DeferWindowPos` with access-denied) must not abort the
    // frame for all other windows. Positions are re-asserted every
    // frame and again by the normal sync path.
    for (native, frame) in &entries {
      if let Err(err) =
        native.set_window_pos(&WindowZOrder::Normal, frame, position_flags)
      {
        tracing::debug!("Animation skipped unmovable window: {err}");
      }
    }
  }

  Ok(())
}

#[cfg(test)]
mod tests {
  use wm_platform::Rect;

  use super::{ease_out_cubic, interpolate_rect};

  #[test]
  fn easing_has_smooth_endpoints() {
    assert_eq!(ease_out_cubic(0.0), 0.0);
    assert_eq!(ease_out_cubic(1.0), 1.0);
    let mid = ease_out_cubic(0.5);
    assert!(mid > 0.8, "expected decisive start, got {mid}");
    assert!(mid < 0.95, "expected graceful landing, got {mid}");
  }

  #[test]
  fn interpolates_rect_edges() {
    let start = Rect::from_xy(0, 10, 100, 80);
    let end = Rect::from_xy(200, 10, 100, 80);

    assert_eq!(interpolate_rect(&start, &end, 0.0), start);
    assert_eq!(
      interpolate_rect(&start, &end, 0.5),
      Rect::from_xy(100, 10, 100, 80)
    );
    assert_eq!(interpolate_rect(&start, &end, 1.0), end);
  }
}
