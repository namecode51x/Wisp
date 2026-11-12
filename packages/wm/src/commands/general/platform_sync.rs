use anyhow::Context;
#[cfg(target_os = "windows")]
use std::time::Duration;

#[cfg(target_os = "windows")]
use wm_common::WindowEffectConfig;
use wm_common::{
  CursorJumpTrigger, DisplayState, HideCorner, HideMethod, WindowState,
  WmEvent,
};
#[cfg(target_os = "windows")]
use wm_platform::{CornerStyle, NativeWindow, OpacityValue};
use wm_platform::{Rect, WindowZOrder};

#[cfg(target_os = "windows")]
use crate::animation::{self, SlideTrack};
#[cfg(target_os = "windows")]
use wm_platform::NativeWindowWindowsExt;

use crate::{
  models::{Container, WindowContainer},
  traits::{CommonGetters, PositionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn platform_sync(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let prof_sync = std::time::Instant::now();

  let focused_container =
    state.focused_container().context("No focused container.")?;

  // A layout change is only animated when it comes from a window-move
  // command (`move --direction`, e.g. moving windows with
  // `alt+ctrl+arrows`). Everything else (opening/closing windows, focus
  // changes, resizing) is applied instantly, so the only animations are
  // the workspace slide and the window move.
  let animate_layout = state.animate_layout_change;
  state.animate_layout_change = false;

  // While the shell minimizes windows in a burst (e.g. Win+D), a window
  // whose model state still says tiling gets restored below to be moved
  // into place. That fights the shell and makes windows pop back over the
  // desktop, so restores are skipped during the burst.
  let allow_restore = !state
    .last_window_minimized_at
    .is_some_and(|time| time.elapsed().as_millis() < 500);

  if state.pending_sync.needs_focus_update() {
    let prof_focus = std::time::Instant::now();
    sync_focus(&focused_container, state)?;
    crate::prof::record("sync_focus", prof_focus);
  }

  if !state.pending_sync.containers_to_redraw().is_empty()
    || !state.pending_sync.workspaces_to_reorder().is_empty()
  {
    let prof_redraw = std::time::Instant::now();

    redraw_containers(
      &focused_container,
      state,
      config,
      allow_restore,
      animate_layout,
    )?;

    crate::prof::record("sync_redraw", prof_redraw);
  }

  if state.pending_sync.needs_cursor_jump()
    && config.value.general.cursor_jump.enabled
  {
    jump_cursor(focused_container.clone(), state, config)?;
  }

  if state.pending_sync.needs_focused_effect_update()
    || state.pending_sync.needs_all_effects_update()
  {
    let prof_effects = std::time::Instant::now();
    // Keep reference to the previous window that had focus effects
    // applied.
    let prev_effects_window = state.prev_effects_window.clone();

    if let Ok(window) = focused_container.as_window_container() {
      apply_window_effects(&window, true, config);
      state.prev_effects_window = Some(window.clone());
    } else {
      state.prev_effects_window = None;
    }

    // Get windows that should have the unfocused border applied to them.
    // For the sake of performance, we only update the border of the
    // previously focused window. If the `reset_window_effects` flag is
    // passed, the unfocused border is applied to all unfocused windows.
    let unfocused_windows =
      if state.pending_sync.needs_all_effects_update() {
        state.windows()
      } else {
        prev_effects_window.into_iter().collect()
      }
      .into_iter()
      .filter(|window| window.id() != focused_container.id());

    for window in unfocused_windows {
      apply_window_effects(&window, false, config);
    }

    crate::prof::record("sync_effects", prof_effects);
  }

  state.pending_sync.clear();

  crate::prof::record("sync_total", prof_sync);

  Ok(())
}

fn sync_focus(
  focused_container: &Container,
  state: &mut WmState,
) -> anyhow::Result<()> {
  let native_window = focused_container.as_window_container().ok();

  // Sets focus to the appropriate target:
  // - If the container is a window, focuses that window.
  // - If the container is a workspace, "resets" focus by focusing the
  //   desktop window.
  //
  // In either case, a `PlatformEvent::WindowFocused` event is subsequently
  // triggered.
  let result = if let Some(window) = native_window {
    tracing::debug!("Setting focus to window: {window}");
    window.native().focus()
  } else {
    tracing::debug!("Setting focus to the desktop window.");
    state.dispatcher.reset_focus()
  };

  if let Err(err) = result {
    tracing::warn!("Failed to set focus: {}", err);
  }

  if state.has_event_subscribers() {
    state.emit_event(WmEvent::FocusChanged {
      focused_container: focused_container.to_dto()?,
    });
  }

  Ok(())
}

/// Finds windows that should be brought to the top of their workspace's
/// z-order.
///
/// Windows are brought to front if they match the focused window's state
/// (floating/tiling) and any of these conditions are met:
///  * Focus has changed to a different window.
///  * Focused window's state has changed (e.g. tiling -> floating).
///  * Focused window has moved to a different workspace.
fn windows_to_bring_to_front(
  focused_container: &Container,
  state: &WmState,
) -> anyhow::Result<Vec<WindowContainer>> {
  use std::collections::HashSet;

  let focused_workspace =
    focused_container.workspace().context("No workspace.")?;

  // Deduplicate workspaces by id in O(1). `PendingSync` already dedups,
  // but focus-change adds the focused workspace on top.
  let mut seen_workspace_ids = HashSet::new();
  let mut workspaces_to_reorder = Vec::new();

  for workspace in state.pending_sync.workspaces_to_reorder() {
    if seen_workspace_ids.insert(workspace.id()) {
      workspaces_to_reorder.push(workspace.clone());
    }
  }

  if state.pending_sync.needs_focus_update()
    && seen_workspace_ids.insert(focused_workspace.id())
  {
    workspaces_to_reorder.push(focused_workspace);
  }

  // Bring forward windows that match the focused state. Only do this for
  // tiling/floating windows.
  let mut windows_to_bring_to_front = Vec::new();
  for workspace in workspaces_to_reorder {
    let Some(focused_descendant) = workspace
      .descendant_focus_order()
      .next()
      .and_then(|container| container.as_window_container().ok())
    else {
      continue;
    };

    // Stacking among plain tiling windows is not observable: they never
    // overlap, so reordering them cannot change what is drawn on top. Only
    // workspaces with a floating or fullscreen window can be affected by
    // the pass below, and issuing a `SetWindowPos` (plus its scheduled
    // re-apply) for every window of the workspace on every focus change is
    // exactly what made focus switches on full workspaces feel sluggish.
    let has_overlapping_window = workspace.descendants().any(|container| {
      container.as_window_container().ok().is_some_and(|window| {
        matches!(
          window.state(),
          WindowState::Floating(_) | WindowState::Fullscreen(_)
        )
      })
    });

    if !has_overlapping_window {
      continue;
    }

    let focused_state = focused_descendant.state();
    let is_relevant_state = matches!(
      focused_state,
      WindowState::Floating(_) | WindowState::Tiling
    );
    if !is_relevant_state {
      continue;
    }

    for descendant in workspace.descendants() {
      let Ok(window) = descendant.as_window_container() else {
        continue;
      };

      // Clone the state once per window instead of once per check. This
      // loop runs for every window of the workspace on each focus change.
      let window_state = window.state();

      if matches!(
        window_state,
        WindowState::Floating(_) | WindowState::Tiling
      ) && window_state.is_same_state(&focused_state)
      {
        windows_to_bring_to_front.push(window);
      }
    }
  }

  Ok(windows_to_bring_to_front)
}

#[allow(clippy::too_many_lines)]
fn redraw_containers(
  focused_container: &Container,
  state: &mut WmState,
  config: &UserConfig,
  allow_restore: bool,
  animate_layout: bool,
) -> anyhow::Result<()> {
  use std::collections::{HashMap, HashSet};

  let windows_to_redraw = state.windows_to_redraw();
  let windows_to_bring_to_front =
    windows_to_bring_to_front(focused_container, state)?;

  // O(1) membership checks instead of linear `Vec::contains`.
  let redraw_ids: HashSet<_> =
    windows_to_redraw.iter().map(|window| window.id()).collect();
  let bring_to_front_ids: HashSet<_> = windows_to_bring_to_front
    .iter()
    .map(|window| window.id())
    .collect();

  let windows_to_update = {
    let mut windows_by_id: HashMap<_, _> = HashMap::new();
    for window in
      windows_to_redraw.iter().chain(&windows_to_bring_to_front)
    {
      windows_by_id.entry(window.id()).or_insert(window);
    }
    let mut windows: Vec<_> = windows_by_id.into_values().collect();

    // Order the windows by focus. Indexing the whole tree is only worth it
    // when more than one window is updated: the common case (focus change,
    // one window moved) needs no ordering, and walking every container on
    // the monitor per sync is pure overhead that grows with window count.
    if windows.len() > 1 {
      // Index focus order once instead of `position()` per window (O(n^2)).
      let focus_index: HashMap<_, usize> = state
        .root_container
        .descendant_focus_order()
        .enumerate()
        .map(|(index, container)| (container.id(), index))
        .collect();

      // Sort the windows to update by their focus order. The most recently
      // focused window will be updated first.
      // TODO: To reduce flicker, redraw windows that will be shown first,
      // then redraw the ones to be hidden last.
      windows.sort_by_key(|window| {
        focus_index.get(&window.id()).copied().unwrap_or(usize::MAX)
      });
    }

    windows
  };

  // Only `PlaceInCorner` needs hide corners. `Cloak` (the default)
  // skips the O(m^2) monitor intersection work entirely; the value is
  // unused by `reposition_window` in that mode.
  let hide_corners_enabled =
    config.value.general.hide_method == HideMethod::PlaceInCorner;
  let hide_corner_by_monitor: HashMap<_, _> = if hide_corners_enabled {
    state
      .monitors_by_hide_corner()
      .into_iter()
      .map(|(monitor, corner)| (monitor.id(), corner))
      .collect()
  } else {
    HashMap::new()
  };

  // Cache focused descendant per workspace to avoid re-walking focus
  // order for every window in the same workspace.
  let mut focused_descendant_cache: HashMap<_, Option<WindowContainer>> =
    HashMap::new();

  // Windows whose reposition is deferred to a post-redraw glide
  // animation. Collected while applying the sync so that a whole layout
  // change animates as one atomic reflow.
  let mut animation_tracks: Vec<(NativeWindow, Rect, Rect)> = Vec::new();

  for window in windows_to_update.iter().rev() {
    let should_bring_to_front = bring_to_front_ids.contains(&window.id());

    let workspace =
      window.workspace().context("Window has no workspace.")?;

    let monitor = window.monitor().context("No monitor.")?;
    let hide_corner = if hide_corners_enabled {
      *hide_corner_by_monitor
        .get(&monitor.id())
        .context("Monitor not found in hide corner map.")?
    } else {
      // Unused when `hide_method` is not `PlaceInCorner`.
      HideCorner::BottomLeft
    };

    // Cache the state for this pass instead of cloning it out of the
    // `RefCell` for each check below.
    let window_state = window.state();

    // Whether the window should be shown above all other windows.
    let z_order = match &window_state {
      WindowState::Floating(config) if config.shown_on_top => {
        WindowZOrder::TopMost
      }
      WindowState::Fullscreen(config) if config.shown_on_top => {
        WindowZOrder::TopMost
      }
      _ if should_bring_to_front => {
        let workspace_id = workspace.id();
        let focused_descendant = focused_descendant_cache
          .entry(workspace_id)
          .or_insert_with(|| {
            workspace
              .descendant_focus_order()
              .next()
              .and_then(|container| container.as_window_container().ok())
          })
          .clone();

        if let Some(focused_descendant) = focused_descendant {
          if window.id() == focused_descendant.id() {
            WindowZOrder::Normal
          } else {
            WindowZOrder::AfterWindow(focused_descendant.native().id())
          }
        } else {
          WindowZOrder::Normal
        }
      }
      _ => WindowZOrder::Normal,
    };

    // Set the z-order of the window.
    //
    // NOTE: macOS doesn't have a robust public API for setting the z-order
    // of a window. See `NativeWindow::raise` for more details.
    #[cfg(target_os = "windows")]
    if should_bring_to_front && !redraw_ids.contains(&window.id()) {
      tracing::debug!("Updating window z-order: {window}");

      if let Err(err) = window.native().set_z_order(&z_order) {
        tracing::warn!("Failed to set window z-order: {}", err);
      }
    }

    // Skip updating the window's position if it only required a z-order
    // change.
    if !redraw_ids.contains(&window.id()) {
      continue;
    }

    // Transition display state depending on whether window will be
    // shown or hidden.
    window.set_display_state(
      match (window.display_state(), workspace.is_displayed()) {
        (DisplayState::Hidden | DisplayState::Hiding, true) => {
          DisplayState::Showing
        }
        (DisplayState::Shown | DisplayState::Showing, false) => {
          DisplayState::Hiding
        }
        _ => window.display_state(),
      },
    );

    let is_visible = matches!(
      window.display_state(),
      DisplayState::Showing | DisplayState::Shown
    );

    match reposition_window(
      window,
      hide_corner,
      &z_order,
      is_visible,
      allow_restore,
      animate_layout,
      config,
    ) {
      Ok(Some((native, start, end))) => {
        animation_tracks.push((native, start, end));
      }
      Ok(None) => {}
      Err(err) => {
        tracing::warn!("Failed to set window position: {}", err);
      }
    }

    // Whether the window is either transitioning to or from fullscreen.
    // TODO: This check can be improved since `prev_state` can be
    // fullscreen without it needing to be marked as not fullscreen.
    #[cfg(target_os = "windows")]
    {
      let is_transitioning_fullscreen =
        match (&window.prev_state(), &window_state) {
          (Some(_), WindowState::Fullscreen(s)) if !s.maximized => true,
          (Some(WindowState::Fullscreen(_)), _) => true,
          _ => false,
        };

      if is_transitioning_fullscreen {
        if let Err(err) = window.native().mark_fullscreen(matches!(
          &window_state,
          WindowState::Fullscreen(_)
        )) {
          tracing::warn!("Failed to mark window as fullscreen: {}", err);
        }
      }
    }

    // Skip setting taskbar visibility if the window is hidden (has no
    // effect). Since cloaked windows are normally always visible in the
    // taskbar, we only need to set visibility if `show_all_in_taskbar` is
    // `false`.
    //
    // The update is handed to a background thread: each `AddTab`/`DeleteTab`
    // is a synchronous shell COM call that costs tens of milliseconds, and
    // the user is waiting on the layout, not on the taskbar buttons.
    #[cfg(target_os = "windows")]
    if config.value.general.hide_method == HideMethod::Cloak
      && !config.value.general.show_all_in_taskbar
      && matches!(
        window.display_state(),
        DisplayState::Showing | DisplayState::Hiding
      )
    {
      wm_platform::set_taskbar_visibility_deferred(
        &window.native(),
        is_visible,
      );
    }
  }

  // Animate the collected layout changes as one atomic reflow. Windows
  // glide from their pre-sync position to the new layout with eased
  // pacing, instead of teleporting.
  if !animation_tracks.is_empty() {
    run_layout_animations(animation_tracks, config, state);
  }

  Ok(())
}

/// Maximum number of windows animated in a single layout reflow.
///
/// Windows beyond the cap are positioned instantly instead (the sync
/// already deferred their move); this keeps `SetWindowPos` storming
/// proportional on very full workspaces.
const MAX_ANIMATION_TRACKS: usize = 40;

/// Runs the collected layout animations.
///
/// Windows glide from their pre-sync position to the new layout with
/// eased pacing and batched moves. Afterwards each window's cached frame
/// is pointed at its final rect so that the resulting flood of OS
/// move/resize notifications (see `handle_window_moved_or_resized`) hits
/// the duplicate-event fast path instead of being mistaken for a user
/// move. This mirrors `sync_frame_cache` in `workspace_transition`.
#[cfg(target_os = "windows")]
fn run_layout_animations(
  tracks: Vec<(NativeWindow, Rect, Rect)>,
  config: &UserConfig,
  state: &WmState,
) {
  let tracks: Vec<(NativeWindow, Rect, Rect)> = tracks
    .into_iter()
    .filter(|(native, start, end)| {
      // Never animate moves that cross monitors: DPI scaling warps the
      // intermediate frames, and motion between displays reads as a
      // teleport rather than a reflow. Position immediately instead.
      let is_same_monitor = is_same_monitor(state, start, end);

      if !is_same_monitor {
        let _ = native.set_frame(end);
      }

      is_same_monitor
    })
    .take(MAX_ANIMATION_TRACKS)
    .collect();

  if tracks.is_empty() {
    return;
  }

  let duration_ms = config
    .value
    .general
    .window_animation
    .duration_ms
    .clamp(80, 300);

  let anim_tracks: Vec<SlideTrack> = tracks
    .iter()
    .map(|(native, start, end)| (native, start, end))
    .collect();

  let _ = animation::run_batched_animation(
    &anim_tracks,
    Duration::from_millis(duration_ms),
  );

  // Point the WM's cached frames at the final rects.
  for (native, _, end) in &tracks {
    if let Some(window) = state.window_from_native(native) {
      let end = end.clone();
      window.update_native_properties(|properties| {
        properties.frame = end;
      });
    }
  }
}

/// Whether two rects sit on the same monitor.
///
/// Rects that fall outside every monitor resolve to `None` on either
/// side, which counts as different and disables the animation.
#[cfg(target_os = "windows")]
fn is_same_monitor(state: &WmState, start: &Rect, end: &Rect) -> bool {
  let start_monitor = state.monitor_at_point(&start.center_point());
  let end_monitor = state.monitor_at_point(&end.center_point());

  start_monitor
    .zip(end_monitor)
    .is_some_and(|(start_monitor, end_monitor)| {
      start_monitor.id() == end_monitor.id()
    })
}

/// Whether the live OS frame already matches the target rect.
///
/// Used to skip redundant `SetWindowPos` calls right after a workspace
/// slide animation. Re-issuing an identical move invalidates the window
/// once more and reads as a blink. A 2px tolerance absorbs DPI rounding
/// and shadow-border drift.
#[cfg(target_os = "windows")]
fn rect_matches_live_frame(live_frame: Option<&Rect>, target: &Rect) -> bool {
  let Some(live) = live_frame else {
    return false;
  };

  const TOLERANCE: i32 = 2;

  (live.x() - target.x()).abs() <= TOLERANCE
    && (live.y() - target.y()).abs() <= TOLERANCE
    && (live.width() - target.width()).abs() <= TOLERANCE
    && (live.height() - target.height()).abs() <= TOLERANCE
}

/// Repositions a window per its current layout rect.
///
/// If `window_animation` is enabled and the change is eligible for
/// animation (plain visible tiling/floating window whose live OS frame
/// differs from the target rect), this defers the move and returns a
/// `Some((native, start_rect, end_rect))` animation track for the caller
/// to run. In that case the move itself must NOT also be applied by the
/// caller.
///
/// Everything non-positional (minimize/maximize/restore, visibility and
/// taskbar handling) is still applied here.
#[allow(clippy::too_many_lines)]
fn reposition_window(
  window: &WindowContainer,
  hide_corner: HideCorner,
  // LINT: `z_order` is only used on Windows.
  #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
  z_order: &WindowZOrder,
  is_visible: bool,
  allow_restore: bool,
  animate_layout: bool,
  config: &UserConfig,
) -> anyhow::Result<Option<(NativeWindow, Rect, Rect)>> {
  let rect = window
    .to_rect()?
    .apply_delta(&window.total_border_delta()?, None);

  // For `HideMethod::PlaceInCorner`, we need to reposition hidden windows
  // to the corner of the monitor.
  if config.value.general.hide_method == HideMethod::PlaceInCorner
    && !is_visible
  {
    const VISIBLE_SLIVER: i32 = 1;

    let monitor_rect = window
      .monitor()
      .context("No monitor.")?
      .native_properties()
      .working_area;

    let frame = window.native_properties().frame;

    let position_y = monitor_rect.bottom - VISIBLE_SLIVER;
    let position_x = match hide_corner {
      HideCorner::BottomLeft => {
        monitor_rect.left + VISIBLE_SLIVER - frame.width()
      }
      HideCorner::BottomRight => monitor_rect.right - VISIBLE_SLIVER,
    };

    // Even though the window size is unchanged, `NativeWindow::set_frame`
    // is used instead of `NativeWindow::reposition` because the latter
    // resulted in occasional incorrect positionings on macOS.
    window.native().set_frame(&Rect::from_xy(
      position_x,
      position_y,
      frame.width(),
      frame.height(),
    ))?;

    return Ok(None);
  }

  if window.active_drag().is_some() {
    window.native().resize(rect.width(), rect.height())?;
  } else {
    #[cfg(target_os = "macos")]
    window.native().set_frame(&rect)?;

    #[cfg(target_os = "windows")]
    {
      use wm_platform::{
        SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE,
        SWP_NOCOPYBITS, SWP_NOSENDCHANGING, WS_MAXIMIZEBOX,
      };

      // Restore window if it's minimized/maximized and shouldn't be. This
      // is needed to be able to move and resize it.
      //
      // The state is cloned out of the `RefCell` once for the whole pass;
      // several checks below need it.
      let window_state = window.state();

      let should_restore = allow_restore
        && match &window_state {
        // Need to restore window if transitioning from maximized
        // fullscreen to non-maximized fullscreen.
        WindowState::Fullscreen(fullscreen) => {
          !fullscreen.maximized && window.native().is_maximized()?
        }
        // No need to restore window if it'll be minimized. Transitioning
        // from maximized to minimized works without having to
        // restore.
        WindowState::Minimized => false,
        _ => {
          window.native().is_minimized()?
            || window.native().is_maximized()?
        }
      };

      if should_restore {
        // Restoring to position has the same effect as `ShowWindow` with
        // `SW_RESTORE`, but doesn't cause a flicker.
        window.native().restore(Some(&rect))?;
      }

      let mut swp_flags = SWP_NOACTIVATE
        | SWP_NOCOPYBITS
        | SWP_NOSENDCHANGING
        | SWP_ASYNCWINDOWPOS;

      // Anti-blink: hidden (cloaked) windows don't need positioning.
      // Moving them while invisible only adds DWM work and can flash
      // during workspace switches right after the slide animation.
      // Their position is re-asserted when they become visible.
      let can_skip_hidden_move = !is_visible
        && !should_restore
        && config.value.general.hide_method == HideMethod::Cloak
        && !matches!(
          window_state,
          WindowState::Minimized | WindowState::Fullscreen(_)
        )
        && !window.has_pending_dpi_adjustment();

      // Read the live frame once. It is needed both to detect windows that
      // are already at their target rect and to build an animation track;
      // querying it per check costs one extra `GetWindowRect` per window on
      // every sync.
      let live_frame = window.native().frame().ok();

      match &window_state {
        WindowState::Minimized => {
          if !window.native().is_minimized()? {
            window.native().minimize()?;
          }
        }
        WindowState::Fullscreen(fullscreen)
          if fullscreen.maximized
            && window.native().has_window_style(WS_MAXIMIZEBOX) =>
        {
          if !window.native().is_maximized()? {
            window.native().maximize()?;
          }

          window.native().set_window_pos(z_order, &rect, swp_flags)?;
        }
        _ => {
          if can_skip_hidden_move {
            // Still ensure visibility state below; skip the move.
          } else if !should_restore
            && !window.has_pending_dpi_adjustment()
            && is_visible
            && rect_matches_live_frame(live_frame.as_ref(), &rect)
          {
            // Already at target after the workspace slide: re-issuing
            // `SetWindowPos` would invalidate once more and blink.
          } else if let Some((native, live_frame)) = animation_track(
            window,
            live_frame.as_ref(),
            &rect,
            is_visible,
            should_restore,
            animate_layout,
            config,
          ) {
            // Defer the move to a glide animation. The whole layout
            // change is animated together by the caller after this sync
            // pass, so windows reflow as one motion.
            if let Err(err) = native.set_z_order(z_order) {
              tracing::debug!("Failed to set z-order for animated move: {err}");
            }

            return Ok(Some((native, live_frame, rect.clone())));
          } else {
            swp_flags |= SWP_FRAMECHANGED;

            window.native().set_window_pos(z_order, &rect, swp_flags)?;

            // When there's a mismatch between the DPI of the monitor and the
            // window, the window might be sized incorrectly after the first
            // move. If we set the position twice, inconsistencies after the
            // first move are resolved.
            if window.has_pending_dpi_adjustment() {
              window.native().set_window_pos(z_order, &rect, swp_flags)?;
            }
          }
        }
      }

      // Set visibility based on the hide method, but only while the window
      // is actually transitioning. Re-asserting the cloak state on every
      // sync costs a DWM call per window, which adds up quickly on
      // workspaces with many windows and is what makes them feel sluggish.
      let is_transitioning = matches!(
        window.display_state(),
        DisplayState::Showing | DisplayState::Hiding
      );

      if is_transitioning {
        if config.value.general.hide_method == HideMethod::Cloak {
          window.native().set_cloaked(!is_visible)?;
        } else if is_visible {
          window.native().show()?;
        } else {
          window.native().hide()?;
        }
      }
    }
  }

  Ok(None)
}

/// Builds the animation track for a deferred move, or `None` if the
/// window should be repositioned instantly.
///
/// A move is animatable when `window_animation` is enabled, the cooldown
/// after a previous animation has elapsed, the window is a plain visible
/// tiling/floating window that doesn't need to be restored (to resume
/// from minimized/maximized or window DPI state), and the live OS frame
/// actually differs from the target rect.
///
/// Returns `None` both for non-animatable windows and for windows whose
/// live frame already matches the target; callers fall through to the
/// normal move in both cases.
#[cfg(target_os = "windows")]
fn animation_track(
  window: &WindowContainer,
  live_frame: Option<&Rect>,
  target: &Rect,
  is_visible: bool,
  should_restore: bool,
  animate_layout: bool,
  config: &UserConfig,
) -> Option<(NativeWindow, Rect)> {
  if !animate_layout
    || !is_visible
    || should_restore
    || window.has_pending_dpi_adjustment()
    || !config.value.general.window_animation.enabled
    || animation::is_cooldown_active()
    || !matches!(
      window.state(),
      WindowState::Tiling | WindowState::Floating(_)
    )
  {
    return None;
  }

  const MOVE_TOLERANCE: i32 = 2;

  let live_frame = live_frame.cloned().filter(|live_frame| {
    (live_frame.x() - target.x()).abs() > MOVE_TOLERANCE
      || (live_frame.y() - target.y()).abs() > MOVE_TOLERANCE
      || (live_frame.width() - target.width()).abs() > MOVE_TOLERANCE
      || (live_frame.height() - target.height()).abs() > MOVE_TOLERANCE
  })?;

  Some((window.native().clone(), live_frame))
}

fn jump_cursor(
  focused_container: Container,
  state: &WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let cursor_jump = &config.value.general.cursor_jump;

  let jump_target = match cursor_jump.trigger {
    CursorJumpTrigger::WindowFocus => Some(focused_container),
    CursorJumpTrigger::MonitorFocus => {
      let target_monitor =
        focused_container.monitor().context("No monitor.")?;

      let cursor_monitor = state
        .dispatcher
        .cursor_position()
        .ok()
        .and_then(|pos| state.monitor_at_point(&pos));

      // Jump to the target monitor if the cursor is not already on it.
      cursor_monitor
        .filter(|monitor| monitor.id() != target_monitor.id())
        .map(|_| target_monitor.into())
    }
  };

  if let Some(jump_target) = jump_target {
    let center = jump_target.to_rect()?.center_point();

    if let Err(err) = state.dispatcher.set_cursor_position(&center) {
      tracing::warn!("Failed to set cursor position: {}", err);
    }
  }

  Ok(())
}

fn apply_window_effects(
  // LINT: `window` is only used on Windows.
  #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
  window: &WindowContainer,
  is_focused: bool,
  config: &UserConfig,
) {
  let window_effects = &config.value.window_effects;

  // LINT: `effect_config` is only used on Windows.
  #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
  let effect_config = if is_focused {
    &window_effects.focused_window
  } else {
    &window_effects.other_windows
  };

  // Skip if both focused + non-focused window effects are disabled.
  #[cfg(target_os = "windows")]
  if window_effects.focused_window.border.enabled
    || window_effects.other_windows.border.enabled
  {
    apply_border_effect(window, effect_config);
  }

  #[cfg(target_os = "windows")]
  if window_effects.focused_window.hide_title_bar.enabled
    || window_effects.other_windows.hide_title_bar.enabled
  {
    apply_hide_title_bar_effect(window, effect_config);
  }

  #[cfg(target_os = "windows")]
  if window_effects.focused_window.corner_style.enabled
    || window_effects.other_windows.corner_style.enabled
  {
    apply_corner_effect(window, effect_config);
  }

  #[cfg(target_os = "windows")]
  if window_effects.focused_window.transparency.enabled
    || window_effects.other_windows.transparency.enabled
  {
    apply_transparency_effect(window, effect_config);
  }
}

#[cfg(target_os = "windows")]
fn apply_border_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  let border_color = if effect_config.border.enabled {
    Some(&effect_config.border.color)
  } else {
    None
  };

  // Single apply on purpose: the old 50ms delayed re-apply doubled DWM
  // work + spawned a task on every focus change for windows that
  // overwrite their own border (rare). Keeps focus switches fast and
  // idle CPU at zero.
  _ = window.native().set_border_color(border_color);
}

#[cfg(target_os = "windows")]
fn apply_hide_title_bar_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  _ = window
    .native()
    .set_title_bar_visibility(!effect_config.hide_title_bar.enabled);
}

#[cfg(target_os = "windows")]
fn apply_corner_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  let corner_style = if effect_config.corner_style.enabled {
    &effect_config.corner_style.style
  } else {
    &CornerStyle::Default
  };

  _ = window.native().set_corner_style(corner_style);
}

#[cfg(target_os = "windows")]
fn apply_transparency_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  let transparency = if effect_config.transparency.enabled {
    &effect_config.transparency.opacity
  } else {
    // Reset the transparency to default.
    &OpacityValue::from_alpha(u8::MAX)
  };

  _ = window.native().set_transparency(transparency);
}
