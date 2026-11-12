// The `windows` or `console` subsystem (default is `console`) determines
// whether a console window is spawned on launch, if not already ran
// through a console. The following prevents this additional console window
// in release mode.
#![cfg_attr(
  all(not(debug_assertions), target_os = "windows"),
  windows_subsystem = "windows"
)]
#![warn(clippy::all, clippy::pedantic)]
#![feature(iterator_try_collect)]

use std::io::IsTerminal;
use std::{env, path::PathBuf, process, time::Duration};

use anyhow::{Context, Error};
use tokio::{process::Command, signal};
use tracing::Level;
use tracing_subscriber::{
  fmt::{self, writer::MakeWriterExt},
  layer::SubscriberExt,
};
use wm_common::{
  AppCommand, InvokeCommand, StartupCommand, Verbosity, WmEvent,
};
#[cfg(target_os = "macos")]
use wm_platform::DispatcherExtMacOs;
use wm_platform::{
  Dispatcher, DisplayListener, EventLoop, KeybindingListener,
  MouseEventKind, MouseListener, PlatformEvent, SingleInstance,
  WindowListener,
};

use crate::{
  event_subscribers::EventSubscribers, ipc_server::IpcServer,
  sys_tray::SystemTray, user_config::UserConfig, wm::WindowManager,
};

mod animation;
mod auto_start;
mod commands;
mod event_subscribers;
mod events;
mod ipc_server;
mod models;
mod pending_sync;
mod prof;
mod sys_tray;
mod traits;
mod user_config;
mod wm;
mod wm_state;

#[cfg(test)]
mod test_utils;

/// Main entry point for the application.
///
/// Conditionally starts the WM or runs a CLI command based on the given
/// subcommand.
fn main() -> anyhow::Result<()> {
  let args = std::env::args().collect::<Vec<_>>();
  let app_command = AppCommand::parse_with_default(&args);

  // `startup` is handled locally (without IPC) so that it works even when
  // the WM isn't running.
  if let AppCommand::Startup { command } = &app_command {
    return run_startup_command(command.as_ref());
  }

  if let AppCommand::Start {
    config_path,
    boot,
    verbosity,
  } = app_command
  {
    // Fewer worker threads = less memory + less boot strain. The WM is
    // event-driven, so 2 threads are plenty.
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(2)
      .thread_name("wisp")
      .enable_all()
      .build()?;
    let (event_loop, dispatcher) = EventLoop::new()?;

    let task_handle = std::thread::spawn(move || {
      rt.block_on(async {
        let start_res =
          start_wm(config_path, boot, verbosity, &dispatcher).await;

        if let Err(err) = &start_res {
          // If unable to start the WM, the error is fatal and a message
          // dialog is shown.
          tracing::error!("{:?}", err);
          dispatcher.show_error_dialog("Fatal error", &err.to_string());
        }

        if let Err(err) = dispatcher.stop_event_loop() {
          // Forcefully exit the process to ensure the event loop is
          // stopped.
          tracing::error!("Failed to stop event loop gracefully: {}", err);
          process::exit(1);
        }

        start_res
      })
    });

    // Run event loop (blocks until shutdown). This must be on the main
    // thread for macOS compatibility.
    event_loop.run()?;

    // Wait for clean exit of the WM.
    task_handle.join().unwrap()
  } else {
    // CLI commands are short-lived: a single-threaded runtime avoids
    // spawning idle worker threads.
    let rt = tokio::runtime::Builder::new_current_thread()
      .enable_all()
      .build()?;
    rt.block_on(wm_cli::start(args))
  }
}

/// Runs the `startup` subcommand, which manages whether Wisp starts
/// automatically at logon.
///
/// The resulting state is printed to stdout.
fn run_startup_command(
  command: Option<&StartupCommand>,
) -> anyhow::Result<()> {
  let command = command.cloned().unwrap_or(StartupCommand::Status);

  let enabled = match command {
    StartupCommand::Status => auto_start::is_enabled(),
    StartupCommand::Enable => {
      auto_start::set_enabled(true)?;
      true
    }
    StartupCommand::Disable => {
      auto_start::set_enabled(false)?;
      false
    }
    StartupCommand::Toggle => auto_start::toggle()?,
  };

  println!(
    "Start automatically at logon: {}.",
    if enabled { "enabled" } else { "disabled" }
  );

  Ok(())
}

/// Enforces `general.start_on_boot` from the user config, if set.
///
/// `null` (the default) leaves the OS startup entry untouched.
fn apply_start_on_boot(start_on_boot: Option<bool>) {
  let Some(start_on_boot) = start_on_boot else {
    return;
  };

  if auto_start::is_enabled() == start_on_boot {
    return;
  }

  if let Err(err) = auto_start::set_enabled(start_on_boot) {
    tracing::warn!("Failed to apply general.start_on_boot: {}", err);
  }
}

#[allow(clippy::too_many_lines)]
async fn start_wm(
  config_path: Option<PathBuf>,
  boot: bool,
  verbosity: Verbosity,
  dispatcher: &Dispatcher,
) -> anyhow::Result<()> {
  setup_logging(&verbosity)?;

  // When launched automatically at logon (`--boot`), yield to boot tasks
  // (below-normal priority) and let the desktop settle before tiling.
  // Priority is restored to normal afterwards so the interactive session
  // stays fluid. An interactively launched WM runs at normal priority.
  if boot {
    tracing::info!(
      "Started at logon; delaying init by 10s for a fast boot."
    );
    set_low_impact_process_mode(true);
    tokio::time::sleep(Duration::from_secs(10)).await;
    set_low_impact_process_mode(false);
  }

  // Ensure that only one instance of the WM is running.
  let _single_instance = SingleInstance::new()?;

  #[cfg(target_os = "macos")]
  {
    if !dispatcher.has_ax_permission(true) {
      anyhow::bail!(
        "Accessibility permissions are not granted. In System Preferences, \
         go to Privacy & Security > Accessibility and enable Wisp."
      );
    }
  }

  // Parse and validate user config.
  let mut config = UserConfig::new(config_path)?;

  // Apply `general.start_on_boot` from the config, if set.
  apply_start_on_boot(config.value.general.start_on_boot);

  // Add application icon to system tray.
  let mut tray = SystemTray::new(&config.path, dispatcher.clone())?;

  // Shared with the IPC server so the WM can skip building event DTOs while
  // nothing is subscribed to events.
  let event_subscribers = EventSubscribers::new();

  let mut wm = WindowManager::new(
    &mut config,
    dispatcher.clone(),
    event_subscribers.clone(),
  )?;

  let mut ipc_server = IpcServer::start(event_subscribers).await?;

  // On Windows, start watcher process for restoring hidden windows on
  // crash. macOS' hidden windows are always accessible.
  #[cfg(target_os = "windows")]
  if let Err(err) = start_watcher_process() {
    tracing::warn!(
      "Failed to start watcher process: {err}{}",
      cfg!(debug_assertions)
        .then_some(".\n Run `cargo build -p wm-watcher` to build it.")
        .unwrap_or_default()
    );
  }

  // On macOS, update the current process' PATH variable so that
  // `shell-exec` can resolve programs defined in the shell's PATH. Skip if
  // running via a terminal.
  #[cfg(target_os = "macos")]
  if !std::io::stdin().is_terminal() {
    update_path_env();
  }

  // Start listening for platform events after populating initial state.
  let mut window_listener = WindowListener::new(dispatcher)?;
  let mut display_listener = DisplayListener::new(dispatcher)?;
  let mut mouse_listener = MouseListener::new(
    if config.value.general.focus_follows_cursor {
      &[MouseEventKind::Move, MouseEventKind::LeftButtonUp]
    } else {
      &[MouseEventKind::LeftButtonUp]
    },
    dispatcher,
  )?;
  let mut keybinding_listener = KeybindingListener::new(
    &config
      .active_keybinding_configs(&[], false)
      .flat_map(|kb| kb.bindings.iter().cloned())
      .collect::<Vec<_>>(),
    dispatcher,
  )?;

  // Run user's startup commands.
  if let Err(err) = wm.process_commands(
    &config.value.general.startup_commands.clone(),
    None,
    &mut config,
  ) {
    tracing::error!("{:?}", err);
    dispatcher.show_error_dialog("Non-fatal error", &err.to_string());
  }

  // Ghost-window reaper. Runs rarely on purpose: every wakeup costs
  // CPU + enumerates all windows, and ghosts are uncommon.
  let mut cleanup_interval = tokio::time::interval(Duration::from_secs(60));
  cleanup_interval
    .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

  // Config auto-reload watcher. A cheap mtime poll (no extra deps); only
  // triggers a reload when the config file actually changes on disk.
  let mut config_watch_interval =
    tokio::time::interval(Duration::from_millis(1000));
  config_watch_interval
    .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
  let mut last_config_modified = config.modified_time();

  loop {
    let res = tokio::select! {
      _ = signal::ctrl_c() => {
        tracing::info!("Received SIGINT signal.");
        break;
      },
      Some(()) = wm.exit_rx.recv() => {
        tracing::info!("Exiting through WM command.");
        break;
      },
      Some(()) = tray.exit_rx.recv() => {
        tracing::info!("Exiting through system tray.");
        break;
      },
      Some(event) = mouse_listener.next_event() => {
        tracing::trace!("Received mouse event: {:?}", event);
        wm.process_event(PlatformEvent::Mouse(event), &mut config)
      },
      Some(event) = window_listener.next_event() => {
        tracing::trace!("Received window event: {:?}", event);
        wm.process_event(PlatformEvent::Window(event), &mut config)
      },
      Some(()) = display_listener.next_event() => {
        tracing::trace!("Received display settings changed event.");
        wm.process_event(PlatformEvent::DisplaySettingsChanged, &mut config)
      },
      Some(event) = keybinding_listener.next_event() => {
        tracing::trace!("Received keyboard event: {:?}", event);
        wm.process_event(PlatformEvent::Keybinding(event), &mut config)
      }
      _ = cleanup_interval.tick() => {
        if wm.state.is_paused {
          Ok(())
        } else {
          wm.state.cleanup_invalid_windows(&config)
        }
      },
      _ = config_watch_interval.tick() => {
        if config.value.general.auto_reload_config {
          let modified = config.modified_time();
          if modified != last_config_modified {
            last_config_modified = modified;
            tracing::info!("Config change detected on disk; reloading.");

            match wm.process_commands(
              &vec![InvokeCommand::WmReloadConfig],
              None,
              &mut config,
            ) {
              Ok(_) => tracing::info!("Config auto-reloaded."),
              Err(err) => {
                tracing::warn!("Config auto-reload failed: {err}");
              }
            }
          }
        }
        Ok(())
      },
      Some((
        message,
        response_tx,
        disconnection_tx
      )) = ipc_server.message_rx.recv() => {
        tracing::debug!("Received IPC message: {:?}", message);

        if let Err(err) = ipc_server.process_message(
          message,
          &response_tx,
          &disconnection_tx,
          &mut wm,
          &mut config,
        ) {
          tracing::error!("{:?}", err);
        }

        Ok(())
      },
      Some(wm_event) = wm.event_rx.recv() => {
        tracing::trace!("Received WM event: {:?}", wm_event);

        // Disable mouse listener when the WM is paused.
        if let WmEvent::PauseChanged { is_paused } = wm_event {
          let _ = mouse_listener.enable(!is_paused);
        }

        // Update keybinding and mouse listeners on config changes.
        if matches!(
          wm_event,
          WmEvent::UserConfigChanged { .. }
            | WmEvent::BindingModesChanged { .. }
            | WmEvent::PauseChanged { .. }
        ) {
          keybinding_listener.update(
            &config
              .active_keybinding_configs(&wm.state.binding_modes, false)
              .flat_map(|kb| kb.bindings.iter().cloned())
              .collect::<Vec<_>>(),
          );

          mouse_listener.set_enabled_events(
            if config.value.general.focus_follows_cursor {
              &[MouseEventKind::Move, MouseEventKind::LeftButtonUp]
            } else {
              &[MouseEventKind::LeftButtonUp]
            },
          )?;
        }

        // Keep the auto-reload watcher in sync with manual reloads so it
        // doesn't redundantly reload right after.
        if matches!(wm_event, WmEvent::UserConfigChanged { .. }) {
          last_config_modified = config.modified_time();
        }

        if let Err(err) = ipc_server.process_event(wm_event) {
          tracing::error!("{:?}", err);
        }

        Ok(())
      },
      Some(()) = tray.config_reload_rx.recv() => {
        let res = wm
          .process_commands(
            &vec![InvokeCommand::WmReloadConfig],
            None,
            &mut config,
          )
          .map(|_| ());
        last_config_modified = config.modified_time();
        res
      },
    };

    if let Err(err) = res {
      tracing::error!("{:?}", err);
      dispatcher.show_error_dialog("Non-fatal error", &err.to_string());
    }
  }

  tracing::info!("Window manager shutting down.");
  wm.cleanup(&mut config, &mut ipc_server);

  Ok(())
}

/// Initialize logging with the specified verbosity level.
///
/// Error logs are saved to `~/.glzr/glazewm/errors.log`.
fn setup_logging(verbosity: &Verbosity) -> anyhow::Result<()> {
  let error_log_dir = home::home_dir()
    .context("Unable to get home directory.")?
    .join(".glzr/glazewm/");

  let error_writer =
    tracing_appender::rolling::never(error_log_dir, "errors.log");

  // Only attach the stdout layer when stdout is an interactive terminal.
  // An installed WM (launched from Explorer, a launcher or a shortcut) has
  // no usable stdout, but the layer would still format every `INFO` line
  // that hot paths emit (focus changes, drags, layout updates) and then
  // throw it away. Formatting includes a timestamp and an allocation per
  // event, which is pure overhead on a window manager.
  let stdout_layer = std::io::stdout().is_terminal().then(|| {
    fmt::Layer::new()
      .with_writer(std::io::stdout.with_max_level(verbosity.level()))
  });

  let subscriber = tracing_subscriber::registry()
    .with(stdout_layer)
    .with(
      // Output to error log file.
      fmt::Layer::new()
        .with_writer(error_writer.with_max_level(Level::ERROR)),
    );

  tracing::subscriber::set_global_default(subscriber)?;

  tracing::info!(
    "Starting WM with log level {:?}.",
    verbosity.level().to_string()
  );

  Ok(())
}

/// Toggles this process between below-normal and normal scheduling
/// priority.
///
/// Below-normal is only used during the logon delay so the WM yields to
/// boot tasks. Once the session is interactive, normal priority keeps
/// window management and animations fluid.
///
/// Windows' "Efficiency Mode" / power throttling is deliberately **not**
/// used: throttling a window manager (lower clocks, efficiency cores)
/// makes every layout pass and animation choppy, which is exactly the
/// lag it should avoid. No-op on non-Windows platforms.
fn set_low_impact_process_mode(below_normal: bool) {
  #[cfg(target_os = "windows")]
  {
    use windows::Win32::System::Threading::{
      GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
      NORMAL_PRIORITY_CLASS,
    };

    let class = if below_normal {
      BELOW_NORMAL_PRIORITY_CLASS
    } else {
      NORMAL_PRIORITY_CLASS
    };

    unsafe {
      let _ = SetPriorityClass(GetCurrentProcess(), class);
    }
  }

  #[cfg(not(target_os = "windows"))]
  let _ = below_normal;
}

/// Launches watcher binary (Windows-only). This is a separate process that
/// is responsible for restoring hidden windows in case the main WM process
/// crashes.
///
/// This assumes the watcher binary exists in the same directory as the
/// WM binary.
#[allow(unused)]
fn start_watcher_process() -> anyhow::Result<tokio::process::Child, Error>
{
  let watcher_path = env::current_exe()?
    .parent()
    .context("Failed to resolve path to the watcher process.")?
    .join("wisp-watcher");

  Command::new(&watcher_path)
    .spawn()
    .context("Failed to start watcher process.")
}

/// Updates the current process' PATH by querying the login shell.
///
/// Apps launched outside a terminal (Spotlight, Finder, login items)
/// inherit a PATH that only contains `/usr/bin:/bin:/usr/sbin:/sbin`. This
/// causes `shell-exec` to fail for binaries that aren't in the system
/// PATH.
#[cfg(target_os = "macos")]
fn update_path_env() {
  let shell =
    std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_string());

  // Use `-l` and `-i` (login + interactive) so that both profile and rc
  // files are sourced.
  let path_var = match std::process::Command::new(&shell)
    .args(["-lic", "printf '%s' \"$PATH\""])
    .output()
  {
    Ok(output) if output.status.success() => {
      String::from_utf8(output.stdout)
        .ok()
        .filter(|path| !path.is_empty())
    }
    _ => None,
  };

  if let Some(path) = path_var {
    std::env::set_var("PATH", path);
  } else {
    tracing::warn!(
      "Failed to query login shell for PATH. Keeping existing PATH."
    );
  }
}
