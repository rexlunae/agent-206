//! Opens the desktop window on a made-up snapshot, for previews and
//! screenshots without a gateway:
//!
//! ```sh
//! cargo run -p a206-desktop --features preview --example preview -- [PAGE] [DESIGN] [SCHEME]
//! ```
//!
//! PAGE is a rail label ("Home", "Chat", "Inbox", ...) or
//! "settings:<section>"; "conversation", "requests" and "finished" open a
//! conversation that waits on an approval, on questions, or on nothing.

fn main() -> Result<(), a206_desktop::StartError> {
    let mut args = std::env::args().skip(1);
    a206_desktop::preview(a206_desktop::Preview {
        page: args.next(),
        design: args.next(),
        scheme: args.next(),
    })
}
