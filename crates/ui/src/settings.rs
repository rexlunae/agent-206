//! Settings pages: connections, commands and git, appearance, and the Agents
//! page.
mod appearance;
mod backends;
mod presets;
mod prompts;
mod providers;
mod tools;
#[allow(unused_imports)]
pub(crate) use appearance::{Appearance, AppearanceBody, AppearanceDialog};
#[allow(unused_imports)]
pub(crate) use prompts::{ModePromptsDialog, ModePromptsEditor, Prompts};
#[allow(unused_imports)]
pub(crate) use providers::{Providers, ProvidersContent};
#[allow(unused_imports)]
pub(crate) use tools::{Tools, ToolsContent};
