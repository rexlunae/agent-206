//! Settings pages: connections, appearance and agent modes.
mod appearance;
mod backends;
mod presets;
mod prompts;
mod providers;
pub(crate) use appearance::{Appearance, AppearanceDialog};
pub(crate) use prompts::Prompts;
pub(crate) use providers::Providers;
