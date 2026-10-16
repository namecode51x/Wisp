use anyhow::Context;
use wm_common::{TilingDirection, WindowState};
use wm_platform::Rect;

use crate::{
  commands::container::wrap_in_split_container,
  models::{Container, SplitContainer},
  traits::{CommonGetters, PositionGetters, TilingDirectionGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

/// Desired split direction for a given rect using Hyprland dwindle logic.
///
/// Splits along the longest side so windows stay as square as possible:
/// wide rects split side-by-side (`Horizontal`), tall rects split stacked
/// (`Vertical`).
pub fn desired_split_direction(rect: &Rect) -> TilingDirection {
  if rect.width() >= rect.height() {
    TilingDirection::Horizontal
  } else {
    TilingDirection::Vertical
  }
}

/// Gets where to insert a new tiling window using Hyprland-like dwindle.
///
/// Rules:
/// - Non-tiling windows always append to the workspace.
/// - If no tiling sibling exists, append to workspace (and auto-rotate an
///   empty workspace to the desired direction based on its rect).
/// - If the sibling's parent already has the desired direction, insert as
///   a sibling after the focused window (fast path, shallow tree).
/// - Otherwise, wrap the focused window in a new `SplitContainer` with the
///   desired direction (dwindle split), then insert after it.
///
/// Returns tuple of (parent container, insertion index). May create an
/// intermediate split container as a side effect.
pub fn smart_insertion_target(
  window_state: &WindowState,
  state: &WmState,
  config: &UserConfig,
) -> anyhow::Result<(Container, usize)> {
  let focused_container =
    state.focused_container().context("No focused container.")?;
  let focused_workspace =
    focused_container.workspace().context("No workspace.")?;

  if *window_state != WindowState::Tiling {
    return Ok((
      focused_workspace.clone().into(),
      focused_workspace.child_count(),
    ));
  }

  let sibling = match focused_container {
    Container::TilingWindow(_) => {
      state.focused_container().context("No focused container.")?
    }
    _ => {
      match focused_workspace
        .descendant_focus_order()
        .find(Container::is_tiling_window)
      {
        Some(found) => found,
        None => {
          // No tiling windows yet: orient empty workspace along its
          // longest side so the first splits look intelligent.
          if let Ok(workspace_rect) = focused_workspace.to_rect() {
            focused_workspace.set_tiling_direction(desired_split_direction(
              &workspace_rect,
            ));
          }
          return Ok((
            focused_workspace.clone().into(),
            focused_workspace.child_count(),
          ));
        }
      }
    }
  };

  let sibling_parent: Container =
    sibling.parent().context("Sibling has no parent.")?;

  let Ok(sibling_parent_dir) = sibling_parent.as_direction_container()
  else {
    return Ok((
      focused_workspace.clone().into(),
      focused_workspace.child_count(),
    ));
  };

  // Rect used to decide split axis. Fall back to parent/workspace rect if
  // the sibling rect can't be resolved.
  let reference_rect = sibling
    .to_rect()
    .or_else(|_| sibling_parent_dir.clone().into_container_rect())
    .or_else(|_| focused_workspace.to_rect());

  let Ok(reference_rect) = reference_rect else {
    return Ok((sibling_parent, sibling.index() + 1));
  };

  let desired = desired_split_direction(&reference_rect);

  // Fast path: parent already splits the right way.
  if sibling_parent_dir.tiling_direction() == desired {
    return Ok((sibling_parent, sibling.index() + 1));
  }

  // If parent is a workspace with a single tiling child, just rotate the
  // workspace instead of creating a redundant split level.
  if sibling_parent.is_workspace() {
    let tiling_count = sibling_parent
      .borrow_children()
      .iter()
      .filter(|child| child.as_tiling_container().is_ok())
      .count();

    if tiling_count <= 1 {
      sibling_parent_dir.set_tiling_direction(desired);
      return Ok((sibling_parent, sibling.index() + 1));
    }
  }

  // Respect user opt-out: without smart placement, always insert as
  // sibling even if the direction is suboptimal.
  if !config.value.window_behavior.smart_placement.enabled {
    return Ok((sibling_parent, sibling.index() + 1));
  }

  // Dwindle split: wrap focused window in a new split with desired
  // direction.
  let sibling_tiling = sibling.as_tiling_container()?;
  let split = SplitContainer::new(desired, config.value.gaps.clone());

  wrap_in_split_container(
    &split,
    &sibling_parent,
    std::slice::from_ref(&sibling_tiling),
  )?;

  Ok((split.into(), 1))
}

/// Helper to get `Rect` from a `DirectionContainer` without importing
/// concrete types at the call site.
trait DirectionRect {
  fn into_container_rect(self) -> anyhow::Result<Rect>;
}

impl DirectionRect for crate::models::DirectionContainer {
  fn into_container_rect(self) -> anyhow::Result<Rect> {
    let container: Container = self.into();
    container.to_rect()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn desired_direction_wide_is_horizontal() {
    let rect = Rect::from_xy(0, 0, 1920, 1080);
    assert_eq!(
      desired_split_direction(&rect),
      TilingDirection::Horizontal
    );
  }

  #[test]
  fn desired_direction_tall_is_vertical() {
    let rect = Rect::from_xy(0, 0, 1080, 1920);
    assert_eq!(desired_split_direction(&rect), TilingDirection::Vertical);
  }

  #[test]
  fn desired_direction_square_prefers_horizontal() {
    let rect = Rect::from_xy(0, 0, 1000, 1000);
    assert_eq!(
      desired_split_direction(&rect),
      TilingDirection::Horizontal
    );
  }
}
