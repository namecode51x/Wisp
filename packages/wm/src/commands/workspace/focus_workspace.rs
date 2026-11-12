#[cfg(target_os = "windows")]
use std::time::Instant;

use anyhow::Context;
use tracing::info;
#[cfg(target_os = "windows")]
use super::workspace_transition::animate_workspace_transition;
use super::activate_workspace;
use crate::{
  commands::{
    container::set_focused_descendant, workspace::deactivate_workspace,
  },
  models::WorkspaceTarget,
  traits::CommonGetters,
  user_config::UserConfig,
  wm_state::WmState,
};

/// Focuses a workspace by a given target.
///
/// This target can be a workspace name, the most recently focused
/// workspace, the next workspace, the previous workspace, or the workspace
/// in a given direction from the currently focused workspace.
///
/// The workspace will be activated if it isn't already active.
pub fn focus_workspace(
  target: WorkspaceTarget,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let focused_workspace = state
    .focused_container()
    .and_then(|focused| focused.workspace())
    .context("No workspace is currently focused.")?;

  let (target_workspace_name, target_workspace) =
    state.workspace_by_target(&focused_workspace, target, config)?;

  // Retrieve or activate the target workspace by its name.
  let target_workspace = match target_workspace {
    Some(_) => anyhow::Ok(target_workspace),
    _ => match target_workspace_name {
      Some(name) => {
        activate_workspace(Some(&name), None, state, config)?;

        Ok(state.workspace_by_name(&name))
      }
      _ => Ok(None),
    },
  }?;

  if let Some(target_workspace) = target_workspace {
    info!("Focusing workspace: {target_workspace}");

    // Get the currently displayed workspace on the same monitor that the
    // workspace to focus is on.
    let displayed_workspace = target_workspace
      .monitor()
      .and_then(|monitor| monitor.displayed_workspace())
      .context("No workspace is currently displayed.")?;

    #[cfg(target_os = "windows")]
    if displayed_workspace.id() != target_workspace.id() {
      // Record the workspace this slide leaves. Hiding its windows makes
      // the OS hand focus to a sibling there, and those focus echoes must
      // not switch back to it (see `handle_window_focused`).
      state.last_workspace_transition = Some((
        displayed_workspace.config().name.clone(),
        Instant::now(),
      ));

      if let Err(err) = animate_workspace_transition(
        &displayed_workspace,
        &target_workspace,
        config,
        state,
      ) {
        tracing::warn!("Failed to animate workspace transition: {err}");
      }
    }

    // Set focus to whichever window last had focus in workspace. If the
    // workspace has no windows, then set focus to the workspace itself.
    let container_to_focus = target_workspace
      .descendant_focus_order()
      .next()
      .unwrap_or_else(|| target_workspace.clone().into());

    set_focused_descendant(&container_to_focus, None);
    state.pending_sync.queue_focus_change();

    // Display the workspace to switch focus to.
    state
      .pending_sync
      .queue_container_to_redraw(displayed_workspace)
      .queue_container_to_redraw(target_workspace);

    // Get empty workspace to destroy (if one is found). Cannot destroy
    // empty workspaces if they're the only workspace on the monitor.
    let workspace_to_destroy =
      state.workspaces().into_iter().find(|workspace| {
        !workspace.config().keep_alive
          && !workspace.has_children()
          && !workspace.is_displayed()
      });

    if let Some(workspace) = workspace_to_destroy {
      deactivate_workspace(workspace, state)?;
    }

    // Save the currently focused workspace as recent.
    state.recent_workspace_name = Some(focused_workspace.config().name);
    state.pending_sync.queue_cursor_jump();
  }

  Ok(())
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
  use wm_platform::Rect;

  use crate::animation::{ease_out_cubic, interpolate_rect};

  #[test]
  fn workspace_transition_easing_has_smooth_endpoints() {
    assert_eq!(ease_out_cubic(0.0), 0.0);
    assert_eq!(ease_out_cubic(1.0), 1.0);
    // Cubic-out is decisive but graceful: well past linear halfway
    // through, yet not snapped like expo.
    let mid = ease_out_cubic(0.5);
    assert!(mid > 0.8, "expected decisive start, got {mid}");
    assert!(mid < 0.95, "expected graceful landing, got {mid}");
  }

  #[test]
  fn workspace_transition_interpolates_window_frames() {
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
