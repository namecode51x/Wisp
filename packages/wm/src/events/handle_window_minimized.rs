use tracing::info;
use wm_common::{try_warn, WindowState};
use wm_platform::NativeWindow;

use crate::{
  commands::{
    container::set_focused_descendant, window::update_window_state,
  },
  traits::WindowGetters,
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn handle_window_minimized(
  native_window: &NativeWindow,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let found_window = state.window_from_native(native_window);

  // Detect shell-initiated minimize-all bursts (e.g. Win+D). The shell
  // minimizes every window in rapid succession, whereas a user-initiated
  // minimize (e.g. `toggle-minimized`) occurs one at a time. During a
  // burst, focus reassignment keeps reasserting focus on
  // natively-minimized windows, which restores them and fights the
  // shell's minimize-all (windows briefly reappear).
  let now = std::time::Instant::now();
  let is_within_burst = state
    .last_window_minimized_at
    .is_some_and(|time| now.duration_since(time).as_millis() < 300);

  state.consecutive_minimize_count = if is_within_burst {
    state.consecutive_minimize_count.saturating_add(1)
  } else {
    1
  };
  state.last_window_minimized_at = Some(now);

  let is_shell_minimize_all = state.consecutive_minimize_count >= 3;
  if is_shell_minimize_all {
    // Cancel any focus override queued by an earlier minimize in the
    // burst, and prevent queued focus changes from restoring a
    // natively-minimized window. Focus sits on the desktop during Win+D
    // and re-syncs on the next real focus change.
    state.pending_sync.clear();
    state.unmanaged_or_minimized_timestamp = None;
    state.is_focus_synced = false;
  }

  // Update the window's state to be minimized.
  if let Some(window) = found_window {
    let is_minimized = try_warn!(window.native().is_minimized());

    window.update_native_properties(|properties| {
      properties.is_minimized = is_minimized;
    });

    if is_minimized && window.state() != WindowState::Minimized {
      info!("Window minimized: {window}");

      let window = update_window_state(
        window.clone(),
        WindowState::Minimized,
        state,
        config,
      )?;

      // Clear the drag state, as a window can be minimized while
      // being dragged (e.g. via `toggle-minimized`).
      // TODO: Investigate other code paths where the drag state should be
      // cleared (e.g. most commands that call `update_window_state`).
      window.set_active_drag(None);

      // Focus should be reassigned after a window has been minimized,
      // except while a shell-initiated minimize-all burst (e.g. Win+D)
      // is in progress; reasserting focus into the burst would keep
      // restoring windows minimized by the shell.
      if !is_shell_minimize_all {
        if let Some(focus_target) =
          state.focus_target_after_removal(&window)
        {
          set_focused_descendant(&focus_target, None);
          state.pending_sync.queue_focus_change().queue_cursor_jump();
          state.unmanaged_or_minimized_timestamp =
            Some(std::time::Instant::now());
        }
      }
    }
  }

  Ok(())
}
