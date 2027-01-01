//! The gateways this computer's profile knows: the one the window shows, the
//! others beside it, and setting them up.
mod health;
mod list;
mod others;
mod paired;
mod profile;
mod setup;

pub use health::HealthChecks;
pub use list::card;
pub use others::{Follow, Showing, cards, follow};
pub use paired::{Paired, peers};
pub use profile::{Known, Profile, place};
#[cfg(any(test, feature = "preview"))]
pub use profile::{SampleProfile, SharedProfile};
pub use setup::{add, first};
