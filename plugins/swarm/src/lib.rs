//! Bundled swarm extension (`agent206.swarm`): shared message board, member
//! roster, task tracker and declarative overview panel built purely on
//! extension-private KV state (`StateGet`/`StatePut`) with zero host
//! capabilities required.

use a206_extension_sdk::{Args, Extension, GuestError, ToolOutput, UiEvent, View, excerpt};

mod board;
mod error;
mod host;
mod model;
mod panel;
mod tools;

struct Swarm;
a206_extension_sdk::export!(Swarm);

impl Extension for Swarm {
    fn tool(name: &str, args: &Args) -> Result<ToolOutput, GuestError> {
        let host = &mut host::Gateway;
        let text = match name {
            "swarm_init" => tools::swarm_init(host, args),
            "swarm_post" => tools::swarm_post(host, args),
            "swarm_read" => tools::swarm_read(host, args),
            "swarm_status" => tools::swarm_status(host, args),
            "swarm_list" => tools::swarm_list(host),
            _ => return Err(GuestError::new("unknown_tool", format!("no tool `{name}`"))),
        }?;
        Ok(ToolOutput {
            text: excerpt(text),
        })
    }

    fn panel(id: &str, event: Option<&UiEvent>) -> Result<View, GuestError> {
        if id != "overview" {
            return Err(GuestError::new("unknown_panel", format!("no panel `{id}`")));
        }
        let host = &mut host::Gateway;
        Ok(panel::render_overview(host, event)?)
    }
}

#[cfg(test)]
mod tests;
