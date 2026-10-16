use std::{
  collections::{HashMap, HashSet},
  env, fs,
  path::PathBuf,
};

use anyhow::{Context, Result};
use wm_common::{
  InvokeCommand, KeybindingConfig, MatchType, ParsedConfig,
  WindowMatchConfig, WindowRuleConfig, WindowRuleEvent, WorkspaceConfig,
};

use crate::{
  models::{Monitor, WindowContainer, Workspace},
  traits::{CommonGetters, WindowGetters},
};

/// Resource string for the sample config file.
const SAMPLE_CONFIG: &str =
  include_str!("../../../resources/assets/sample-config.yaml");

#[derive(Debug)]
pub struct UserConfig {
  /// Path to the user config file.
  pub path: PathBuf,

  /// Parsed user config value.
  pub value: ParsedConfig,

  /// Unparsed user config string.
  pub value_str: String,

  /// Hashmap of window rule event types (e.g. `WindowRuleEvent::Manage`)
  /// and the corresponding window rules of that type.
  window_rules_by_event: HashMap<WindowRuleEvent, Vec<WindowRuleConfig>>,

  /// Position of each configured workspace in `value.workspaces`, keyed by
  /// workspace name. Precomputed so sorting workspaces doesn't rescan the
  /// config per comparison.
  workspace_config_indices: HashMap<String, usize>,
}

impl UserConfig {
  /// Creates an instance of `UserConfig`. Reads and validates the user
  /// config from the given path.
  ///
  /// Creates a new config file from sample if it doesn't exist.
  pub fn new(config_path: Option<PathBuf>) -> anyhow::Result<Self> {
    let default_config_path = home::home_dir()
      .context("Unable to get home directory.")?
      .join(".glzr/glazewm/config.yaml");

    let config_path = config_path
      .or_else(|| env::var("GLAZEWM_CONFIG_PATH").ok().map(PathBuf::from))
      .or_else(|| env::var("WISP_CONFIG_PATH").ok().map(PathBuf::from))
      .unwrap_or(default_config_path);

    let (config_value, config_str) = Self::read(&config_path)?;

    let window_rules_by_event = Self::window_rules_by_event(&config_value);
    let workspace_config_indices =
      Self::workspace_config_indices(&config_value);

    Ok(Self {
      path: config_path,
      value: config_value,
      value_str: config_str,
      window_rules_by_event,
      workspace_config_indices,
    })
  }

  /// Reads and validates the user config from the given path.
  ///
  /// Creates a new config file from sample if it doesn't exist.
  fn read(
    config_path: &PathBuf,
  ) -> anyhow::Result<(ParsedConfig, String)> {
    if !config_path.exists() {
      Self::create_sample(config_path)?;
    }

    let config_str = fs::read_to_string(config_path)
      .context("Unable to read config file.")?;

    // TODO: Improve error formatting of serde_yaml errors. Something
    // similar to https://github.com/AlexanderThaller/format_serde_error
    let config_value = serde_yaml::from_str(&config_str)?;

    Ok((config_value, config_str))
  }

  /// Initializes a new config file from the sample config resource.
  fn create_sample(config_path: &PathBuf) -> Result<()> {
    let parent_dir =
      config_path.parent().context("Invalid config path.")?;

    fs::create_dir_all(parent_dir).with_context(|| {
      format!("Unable to create directory {}.", &config_path.display())
    })?;

    fs::write(config_path, SAMPLE_CONFIG).with_context(|| {
      format!("Unable to write to {}.", config_path.display())
    })?;

    Ok(())
  }

  pub fn reload(&mut self) -> anyhow::Result<()> {
    let (config_value, config_str) = Self::read(&self.path)?;

    self.window_rules_by_event =
      Self::window_rules_by_event(&config_value);
    self.workspace_config_indices =
      Self::workspace_config_indices(&config_value);
    self.value = config_value;
    self.value_str = config_str;

    Ok(())
  }

  fn default_window_rules(
    config_value: &ParsedConfig,
  ) -> Vec<WindowRuleConfig> {
    let mut window_rules = Vec::new();

    let floating_defaults =
      &config_value.window_behavior.state_defaults.floating;

    // Default float rules.
    window_rules.push(WindowRuleConfig {
      commands: vec![InvokeCommand::SetFloating {
        centered: Some(floating_defaults.centered),
        shown_on_top: Some(floating_defaults.shown_on_top),
        x_pos: None,
        y_pos: None,
        width: None,
        height: None,
      }],
      match_window: vec![
        WindowMatchConfig {
          window_class: Some(MatchType::Equals { equals:
          // W10/W11 system dialog shown when moving and deleting files.
          "OperationStatusWindow".to_string(),
        }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_class: Some(MatchType::Equals { equals:
          // W10/W11 system dialogs (e.g. File Explorer save/open dialog).
          "#32770".to_string(),
        }),
          ..WindowMatchConfig::default()
        },
      ],
      on: vec![WindowRuleEvent::Manage],
      run_once: true,
    });

    // Default ignore rules.
    window_rules.push(WindowRuleConfig {
      commands: vec![InvokeCommand::Ignore],
      match_window: vec![
        WindowMatchConfig {
          window_process: Some(MatchType::Equals {
            equals: "SearchApp".to_string(),
          }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_process: Some(MatchType::Equals {
            equals: "SearchHost".to_string(),
          }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_process: Some(MatchType::Equals {
            equals: "ShellExperienceHost".to_string(),
          }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_process: Some(MatchType::Equals {
            // W10/11 start menu.
            equals: "StartMenuExperienceHost".to_string(),
          }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_process: Some(MatchType::Equals {
            // W10/11 screen snipping tool.
            equals: "ScreenClippingHost".to_string(),
          }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_process: Some(MatchType::Equals {
            // W11 lock screen.
            equals: "LockApp".to_string(),
          }),
          ..WindowMatchConfig::default()
        },
      ],
      on: vec![WindowRuleEvent::Manage],
      run_once: true,
    });

    window_rules
  }

  fn window_rules_by_event(
    config_value: &ParsedConfig,
  ) -> HashMap<WindowRuleEvent, Vec<WindowRuleConfig>> {
    let mut window_rules_by_event = HashMap::new();

    // Combine user-defined window rules with the default ones.
    let default_window_rules = Self::default_window_rules(config_value);
    let all_window_rules = config_value
      .window_rules
      .iter()
      .chain(default_window_rules.iter());

    for window_rule in all_window_rules {
      for event_type in &window_rule.on {
        window_rules_by_event
          .entry(event_type.clone())
          .or_insert_with(Vec::new)
          .push(window_rule.clone());
      }
    }

    window_rules_by_event
  }

  /// Maps each configured workspace name to its position in
  /// `value.workspaces` (first occurrence wins, matching `Vec::position`).
  fn workspace_config_indices(
    config_value: &ParsedConfig,
  ) -> HashMap<String, usize> {
    let mut indices = HashMap::new();

    for (index, workspace) in config_value.workspaces.iter().enumerate() {
      indices.entry(workspace.name.clone()).or_insert(index);
    }

    indices
  }

  /// Window rules that should be applied to the window when the given
  /// event occurs.
  pub fn pending_window_rules(
    &self,
    window: &WindowContainer,
    event: &WindowRuleEvent,
  ) -> Vec<WindowRuleConfig> {
    // Read the window's native properties once instead of cloning them
    // separately for each field.
    let native_properties = window.native_properties();
    let window_title = &native_properties.title;
    #[cfg(target_os = "windows")]
    let window_class = &native_properties.class_name;
    let window_process = &native_properties.process_name;

    // Clone the already-ran rules once instead of once per candidate rule.
    let done_window_rules = window.done_window_rules();

    let pending_window_rules = self
      .window_rules_by_event
      .get(event)
      .unwrap_or(&Vec::new())
      .iter()
      .filter(|rule| {
        // Skip if window has already ran the rule.
        if done_window_rules.contains(rule) {
          return false;
        }

        // Check if the window matches the rule.
        rule.match_window.iter().any(|match_config| {
          let is_process_match = match_config
            .window_process
            .as_ref()
            .is_none_or(|match_type| match_type.is_match(window_process));

          let is_class_match = {
            #[cfg(target_os = "windows")]
            {
              match_config.window_class.as_ref().is_none_or(|match_type| {
                match_type.is_match(window_class)
              })
            }
            #[cfg(not(target_os = "windows"))]
            {
              match_config.window_class.is_none()
            }
          };

          let is_title_match = match_config
            .window_title
            .as_ref()
            .is_none_or(|match_type| match_type.is_match(window_title));

          is_process_match && is_class_match && is_title_match
        })
      })
      .cloned()
      .collect::<Vec<_>>();

    pending_window_rules
  }

  pub fn inactive_workspace_configs(
    &self,
    active_workspaces: &[Workspace],
  ) -> Vec<&WorkspaceConfig> {
    // Collect the active workspace names once (O(m)) rather than comparing
    // every config workspace against every active one (O(n*m)).
    let active_names: HashSet<String> = active_workspaces
      .iter()
      .map(|workspace| workspace.config().name)
      .collect();

    self
      .value
      .workspaces
      .iter()
      .filter(|config| !active_names.contains(&config.name))
      .collect()
  }

  pub fn workspace_config_for_monitor(
    &self,
    monitor: &Monitor,
    active_workspaces: &[Workspace],
  ) -> Option<&WorkspaceConfig> {
    let inactive_configs =
      self.inactive_workspace_configs(active_workspaces);
    let scratchpad = &self.value.general.scratchpad.workspace;

    inactive_configs.into_iter().find(|&config| {
      // Never auto-activate the scratchpad workspace; it's only shown on
      // demand via the scratchpad commands.
      config.name != *scratchpad
        && config
          .bind_to_monitor
          .as_ref()
          .is_some_and(|monitor_index| {
            monitor.index() == *monitor_index as usize
          })
    })
  }

  /// Gets the first inactive workspace config, prioritizing configs that
  /// don't have a monitor binding.
  pub fn next_inactive_workspace_config(
    &self,
    active_workspaces: &[Workspace],
  ) -> Option<&WorkspaceConfig> {
    let inactive_configs =
      self.inactive_workspace_configs(active_workspaces);
    let scratchpad = &self.value.general.scratchpad.workspace;

    // Never auto-activate the scratchpad workspace.
    let available = inactive_configs
      .into_iter()
      .filter(|config| config.name != *scratchpad)
      .collect::<Vec<_>>();

    available
      .iter()
      .find(|config| config.bind_to_monitor.is_none())
      .or(available.first())
      .copied()
  }

  pub fn workspace_config_index(
    &self,
    workspace_name: &str,
  ) -> Option<usize> {
    self.workspace_config_indices.get(workspace_name).copied()
  }

  pub fn sort_workspaces(&self, workspaces: &mut [Workspace]) {
    // `sort_by_cached_key` computes the key once per workspace (O(n)) instead
    // of once per comparison (O(n log n)), and the key lookup is now O(1).
    workspaces.sort_by_cached_key(|workspace| {
      self.workspace_config_index(&workspace.config().name)
    });
  }

  /// Keybinding configs that should be active for the current binding mode
  /// and pause state.
  ///
  /// By default (`general.binding_modes_replace: false`), an active binding
  /// mode's keybindings are *layered* on top of the default keybindings, so
  /// global shortcuts stay usable while a mode is active. Mode keybindings
  /// are appended last and therefore take precedence on conflicts.
  ///
  /// When `general.binding_modes_replace` is `true`, an active binding mode
  /// *replaces* the default keybindings (legacy behavior).
  ///
  /// When paused, only the configs with `InvokeCommand::WmTogglePause` are
  /// returned so that unpausing remains possible.
  pub fn active_keybinding_configs<'a>(
    &'a self,
    binding_modes: &'a [wm_common::BindingModeConfig],
    is_paused: bool,
  ) -> impl Iterator<Item = &'a KeybindingConfig> {
    // Borrow the configs instead of cloning the whole list on every
    // keystroke. The returned iterator yields references into `self`.
    let source_configs: Box<dyn Iterator<Item = &KeybindingConfig> + 'a> =
      if self.value.general.binding_modes_replace {
        if let Some(first_mode) = binding_modes.first() {
          Box::new(first_mode.keybindings.iter())
        } else {
          Box::new(self.value.keybindings.iter())
        }
      } else {
        // Layer: defaults first, then mode keybindings (mode wins on ties).
        Box::new(self.value.keybindings.iter().chain(
          binding_modes
            .iter()
            .flat_map(|mode| mode.keybindings.iter()),
        ))
      };

    source_configs.filter(move |kb| {
      if is_paused {
        kb.commands
          .contains(&wm_common::InvokeCommand::WmTogglePause)
      } else {
        true
      }
    })
  }

  /// Returns the last modification time of the config file, if available.
  ///
  /// Used by the auto-reload watcher to detect changes on disk.
  pub fn modified_time(&self) -> Option<std::time::SystemTime> {
    fs::metadata(&self.path)
      .ok()
      .and_then(|metadata| metadata.modified().ok())
  }
}
