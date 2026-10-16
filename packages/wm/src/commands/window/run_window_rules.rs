use tracing::info;
use wm_common::{InvokeCommand, WindowRuleEvent};

use crate::{
  models::WindowContainer,
  traits::{CommonGetters, WindowGetters},
  user_config::UserConfig,
  wm::WindowManager,
  wm_state::WmState,
};

/// Returns the window (if it's still attached) after running the window
/// rules.
pub fn run_window_rules(
  window: WindowContainer,
  event_type: &WindowRuleEvent,
  state: &mut WmState,
  config: &mut UserConfig,
) -> anyhow::Result<Option<WindowContainer>> {
  let pending_window_rules =
    config.pending_window_rules(&window, event_type);

  let mut subject_window = window;

  for rule in pending_window_rules {
    info!("Running window rule with commands: {:?}.", rule.commands);

    for command in &rule.commands {
      // Transient dialogs (file pickers, save/download confirmations, modal
      // prompts) must stay on the workspace where they were opened, next to
      // the window that owns them. Window rules are matched by process, so a
      // rule like `move --workspace 9` meant for the parent app also matches
      // its dialogs. Moving a dialog to another workspace makes it vanish
      // from the current one; and when the dialog is already on the target
      // workspace, `toggle_workspace_on_refocus` would relocate it to a
      // completely unrelated (recent) workspace.
      if matches!(command, InvokeCommand::Move(_))
        && is_transient_dialog(&subject_window)
      {
        info!(
          "Skipping move command for transient dialog: {subject_window}."
        );
        continue;
      }

      WindowManager::run_command(
        command,
        subject_window.clone().into(),
        state,
        config,
      )?;

      // Update the subject container in case the container type changes.
      // For example, when going from a tiling to a floating window.
      subject_window = if subject_window.is_detached() {
        match state.window_from_native(&subject_window.native()) {
          Some(window) => window,
          None => return Ok(None),
        }
      } else {
        subject_window
      }
    }

    // Add the window rule as done.
    if rule.run_once {
      let window_rules = subject_window
        .done_window_rules()
        .into_iter()
        .chain(std::iter::once(rule));

      subject_window.set_done_window_rules(window_rules.collect());
    }
  }

  Ok(Some(subject_window))
}

/// Whether the window is a transient dialog, i.e. a top-level window that is
/// owned by another window, or that uses the standard Windows dialog class
/// (`#32770`). This includes file pickers and save/download confirmations.
///
/// # Platform-specific
///
/// This is only implemented on Windows. Always returns `false` on other
/// platforms.
fn is_transient_dialog(window: &WindowContainer) -> bool {
  #[cfg(target_os = "windows")]
  {
    use wm_platform::NativeWindowWindowsExt;

    let native_window = window.native();

    if native_window.has_owner_window() {
      return true;
    }

    return native_window
      .class_name()
      .map(|class_name| class_name == "#32770")
      .unwrap_or(false);
  }

  #[cfg(not(target_os = "windows"))]
  {
    let _ = window;
    false
  }
}
