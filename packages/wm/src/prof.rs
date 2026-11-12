//! Optional profiling helper.
//!
//! Disabled unless the `WISP_PROFILE` environment variable was set when the
//! process started; in that case timing records are appended to the file
//! named by `WISP_PROFILE_FILE` (or `ws-profile.log`). The lookup is cached
//! once, so a normal run pays a single relaxed load per record and nothing
//! else.

use std::sync::OnceLock;
use std::time::Instant;

/// Whether profiling was enabled for this process.
fn enabled() -> bool {
  static ENABLED: OnceLock<bool> = OnceLock::new();

  *ENABLED.get_or_init(|| std::env::var_os("WISP_PROFILE").is_some())
}

/// Appends `<label>: <elapsed>ms` to the profile file when profiling is
/// enabled.
pub fn record(label: &str, start: Instant) {
  record_ms(label, start.elapsed().as_millis());
}

/// Appends an already measured value (in milliseconds) to the profile file
/// when profiling is enabled.
pub fn record_ms(label: &str, ms: u128) {
  if !enabled() {
    return;
  }

  let path = std::env::var("WISP_PROFILE_FILE")
    .unwrap_or_else(|_| "ws-profile.log".to_string());

  use std::io::Write;

  if let Ok(mut file) = std::fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(path)
  {
    let _ = writeln!(file, "{label}: {ms}ms");
  }
}
