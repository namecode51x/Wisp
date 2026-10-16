//! Manages the OS startup entry that launches Wisp automatically at logon.
//!
//! The logic lives here (rather than in the system tray) so that it can also
//! be driven by the `startup` subcommand and by `general.start_on_boot` in
//! the user config.

use auto_launch::AutoLaunch;

/// Name shown for the startup entry in the OS startup settings.
const APP_NAME: &str = "Wisp";

/// Arguments used when launching the WM automatically at logon. The `--boot`
/// flag makes logon starts use delayed, low-impact init so that boot stays
/// fast.
#[cfg(target_os = "windows")]
const BOOT_ARGS: &[&str] = &["start", "--boot"];

#[cfg(target_os = "macos")]
const BOOT_ARGS: &[&str] = &[];

/// Builds an [`AutoLaunch`] instance that manages the startup entry for the
/// currently running executable.
fn auto_launch_instance() -> anyhow::Result<AutoLaunch> {
  let exe_path = std::env::current_exe()?.to_string_lossy().to_string();

  #[cfg(target_os = "windows")]
  let instance = AutoLaunch::new(APP_NAME, &exe_path, BOOT_ARGS);

  #[cfg(target_os = "macos")]
  let instance =
    AutoLaunch::new(APP_NAME, &exe_path, false, BOOT_ARGS);

  Ok(instance)
}

/// Whether Wisp is currently configured to start automatically at logon.
///
/// Returns `false` if the state can't be determined, so this is safe to call
/// from contexts where the answer only affects a checkbox.
pub(crate) fn is_enabled() -> bool {
  auto_launch_instance()
    .and_then(|instance| instance.is_enabled().map_err(Into::into))
    .unwrap_or(false)
}

/// Enables or disables starting Wisp automatically at logon.
pub(crate) fn set_enabled(enabled: bool) -> anyhow::Result<()> {
  let instance = auto_launch_instance()?;

  if enabled {
    instance.enable()?;
  } else {
    instance.disable()?;
  }

  Ok(())
}

/// Toggles whether Wisp starts automatically at logon and returns the new
/// state.
pub(crate) fn toggle() -> anyhow::Result<bool> {
  let enabled = !is_enabled();
  set_enabled(enabled)?;

  Ok(enabled)
}
