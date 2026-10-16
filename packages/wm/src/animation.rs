//! Shared animation primitives for workspace switching.
//!
//! Animates window frames with eased pacing at 60fps with batched window
//! position updates.
//!
//! Only workspace switches animate (Hyprland-like slide of every window
//! between layout frames).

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

    // Reused across frames to avoid a per-frame heap allocation.
    let mut frames: Vec<Rect> = Vec::with_capacity(tracks.len());

    loop {
      let elapsed = start_time.elapsed();
      if elapsed >= duration {
        break;
      }

      let progress =
        (elapsed.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0);

      move_tracks(tracks, ease_out_cubic(progress), &mut frames)?;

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

    move_tracks(tracks, 1.0, &mut frames)?;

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
) -> anyhow::Result<()> {
  // Reuse the caller's buffer instead of allocating a new frame vec.
  frames.clear();
  frames.extend(
    tracks
      .iter()
      .map(|(_, start, end)| interpolate_rect(start, end, eased_progress)),
  );

  let entries: Vec<(&NativeWindow, &Rect)> = tracks
    .iter()
    .zip(frames.iter())
    .map(|((native, _, _), frame)| (*native, frame))
    .collect();

  if NativeWindow::set_window_pos_batch(&entries).is_err() {
    let position_flags = SWP_ASYNCWINDOWPOS
      | SWP_NOACTIVATE
      | SWP_NOSENDCHANGING
      | SWP_NOZORDER;

    // Best-effort: one unmovable window (e.g. a protected dialog
    // rejecting `DeferWindowPos` with access-denied) must not abort the
    // frame for all other windows. Positions are re-asserted every
    // frame and again by the normal sync path.
    for ((native, _, _), frame) in tracks.iter().zip(frames.iter()) {
      if let Err(err) =
        native.set_window_pos(&WindowZOrder::Normal, frame, position_flags)
      {
        tracing::debug!("Skipping unmovable window frame: {err}");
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
