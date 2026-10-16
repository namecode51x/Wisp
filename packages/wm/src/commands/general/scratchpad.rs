use anyhow::Context;
use tracing::info;
use wm_common::{FloatingStateConfig, WindowState};

use crate::{
  commands::{
    window::{
      move_window_to_workspace, set_window_position, update_window_state,
      WindowPositionTarget,
    },
    workspace::focus_workspace,
  },
  models::WorkspaceTarget,
  traits::{CommonGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

/// Sends the focused window to the scratchpad (special) workspace and
/// hides it.
///
/// The window is made a centered floating window so that it looks like an
/// overlay when the scratchpad is shown. Focus is retained in the current
/// workspace, so the scratchpad stays hidden until toggled.
pub fn send_to_scratchpad(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let scratchpad_name = scratchpad_workspace(config)?.to_string();

  let window = state
    .focused_container()
    .and_then(|container| container.as_window_container().ok())
    .context("No focused window to send to the scratchpad.")?;

  info!("Sending window to scratchpad: {window}");

  // Float the window first so that it becomes a direct child of the
  // workspace and can be moved without tiling insertion logic.
  let window = update_window_state(
    window,
    WindowState::Floating(FloatingStateConfig {
      centered: true,
      shown_on_top: false,
    }),
    state,
    config,
  )?;

  // Move it into the scratchpad workspace (activated on demand). Focus is
  // retained in the current workspace, so the scratchpad stays hidden.
  move_window_to_workspace(
    window.clone(),
    WorkspaceTarget::Name(scratchpad_name),
    state,
    config,
  )?;

  // Center the window within its new (scratchpad) workspace, unless the
  // user has manually placed it before.
  let window = state
    .container_by_id(window.id())
    .and_then(|container| container.as_window_container().ok())
    .unwrap_or(window);

  if !window.has_custom_floating_placement() {
    set_window_position(
      window,
      &WindowPositionTarget::Centered,
      state,
    )?;
  }

  Ok(())
}

/// Shows the scratchpad workspace if it's hidden, or returns to the
/// previously focused workspace if it's already shown.
pub fn toggle_scratchpad(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let scratchpad_name = scratchpad_workspace(config)?.to_string();

  let focused_workspace_name = state
    .focused_container()
    .and_then(|container| container.workspace())
    .map(|workspace| workspace.config().name);

  if focused_workspace_name.as_deref() == Some(scratchpad_name.as_str()) {
    // Scratchpad is already shown: hide it by returning to the previously
    // focused workspace.
    focus_workspace(WorkspaceTarget::Recent, state, config)
  } else {
    // Show the scratchpad (activating it on demand).
    focus_workspace(
      WorkspaceTarget::Name(scratchpad_name),
      state,
      config,
    )
  }
}

/// Gets the name of the scratchpad workspace from config, validating that
/// it is defined under `workspaces`.
fn scratchpad_workspace(config: &UserConfig) -> anyhow::Result<&str> {
  let name = config.value.general.scratchpad.workspace.as_str();

  anyhow::ensure!(
    config.value.workspaces.iter().any(|workspace| workspace.name == name),
    "Scratchpad workspace '{name}' is not defined under `workspaces` in the config."
  );

  Ok(name)
}
