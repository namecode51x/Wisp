mod activate_workspace;
mod deactivate_workspace;
mod focus_workspace;
mod move_workspace_in_direction;
mod sort_workspaces;
mod update_workspace_config;
#[cfg(target_os = "windows")]
mod workspace_transition;

pub use activate_workspace::*;
pub use deactivate_workspace::*;
pub use focus_workspace::*;
pub use move_workspace_in_direction::*;
pub use sort_workspaces::*;
pub use update_workspace_config::*;
#[cfg(target_os = "windows")]
pub(crate) use workspace_transition::animate_workspace_transition;
