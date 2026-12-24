//! The colors [`a206_core::words::Tone`] has in this client.
use a206_core::words::Tone;
use fc_dioxus::prelude::BadgeTone;

pub(crate) fn badge_tone(tone: Tone) -> BadgeTone {
    match tone {
        Tone::Neutral => BadgeTone::Neutral,
        Tone::Accent => BadgeTone::Accent,
        Tone::Success => BadgeTone::Success,
        Tone::Warning => BadgeTone::Warning,
        Tone::Danger => BadgeTone::Danger,
        Tone::Info => BadgeTone::Info,
    }
}
