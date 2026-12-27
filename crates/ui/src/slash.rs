//! Running the slash commands typed in a conversation's composer.
use crate::{
    State, dispatch,
    palette::{self, Action},
};
use a206_core::Command;
pub(crate) use a206_core::slash::*;

/// Runs a resolved command the way the palette and the page's buttons do.
pub(crate) fn run(state: State, command: Command) {
    match command {
        Command::CreateThread { .. } => palette::run(state, Action::NewConversation),
        command => dispatch(state, command),
    }
}
