//! Bundled document viewers extension (`agent206.viewers`): read-only inspection
//! of Jupyter notebooks (`.ipynb`), CSV/TSV tables, and PDF documents, plus a
//! declarative overview panel of workspace documents. Every file read or scan is
//! a host call authorized by the gateway against `read_workspace`.
use a206_extension_sdk::{Args, Extension, GuestError, ToolOutput, UiEvent, View, excerpt};

mod agl;
mod error;
mod host;
mod notebook;
mod panel;
mod pdf;
mod table;
mod tools;

struct Viewers;
a206_extension_sdk::export!(Viewers);

impl Extension for Viewers {
    fn tool(name: &str, args: &Args) -> Result<ToolOutput, GuestError> {
        let host = &mut host::Gateway;
        let text = match name {
            "notebook_read" => tools::notebook_read(host, args),
            "notebook_outline" => tools::notebook_outline(host, args),
            "table_read" => tools::table_read(host, args),
            "pdf_read" => tools::pdf_read(host, args),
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
        panel::overview(host, event).map_err(GuestError::from)
    }
}

#[cfg(test)]
mod tests;
