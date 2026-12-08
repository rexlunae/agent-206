//! Settings pages: connections, commands and git, appearance, and the Agents
//! page.
mod appearance;
mod backends;
mod presets;
mod prompts;
mod providers;
mod tools;
pub(crate) use appearance::{Appearance, AppearanceDialog};
pub(crate) use prompts::Prompts;
pub(crate) use providers::Providers;
pub(crate) use tools::Tools;
