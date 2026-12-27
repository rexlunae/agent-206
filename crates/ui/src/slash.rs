//! Running the slash commands typed in a conversation's composer.
use crate::{
    State, client,
    palette::{self, Action},
};
use a206_core::Command;
pub(crate) use a206_core::slash::*;

/// Runs a resolved command the way the palette and the page's buttons do;
/// `refused` gives back what was typed when the gateway does not take it.
pub(crate) fn run(state: State, command: Command, refused: impl FnOnce() + 'static) {
    match command {
        Command::CreateThread { .. } => palette::run(state, Action::NewConversation),
        command => client::dispatch_or(state, command, refused),
    }
}
