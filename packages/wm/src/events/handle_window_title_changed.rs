use tracing::info;
use wm_common::{try_warn, WindowRuleEvent, WmEvent};
use wm_platform::NativeWindow;

use crate::{
  commands::window::run_window_rules,
  traits::{CommonGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn handle_window_title_changed(
  native_window: &NativeWindow,
  state: &mut WmState,
  config: &mut UserConfig,
) -> anyhow::Result<()> {
  let found_window = state.window_from_native(native_window);

  if let Some(window) = found_window {
    info!("Window title changed: {window}");

    let title = try_warn!(window.native().title());

    window.update_native_properties(|properties| {
      properties.title = title;
    });

    // Emit an event so hooks (e.g. status bars) can react to title changes.
    // The DTO is only built when a client is actually subscribed.
    if state.has_event_subscribers() {
      if let Ok(dto) = window.clone().to_dto() {
        state.emit_event(WmEvent::WindowTitleChanged { window: dto });
      }
    }

    // Run window rules for title change events.
    run_window_rules(
      window,
      &WindowRuleEvent::TitleChange,
      state,
      config,
    )?;
  }

  Ok(())
}
