//! The marks a sealed environment shows on the main profile's providers
//! (ENV-017, ENV-018): their calls and keys stay with the main vault, so the
//! environment does not secure them.
use a206_core::ProviderConfig;
use fc_dioxus::prelude::*;

/// The icon the marks carry. The icon set has no open padlock yet, so the
/// warning sign stands in for it.
pub(crate) const ICON: IconName = IconName::Warning;
/// The label every mark carries.
pub(crate) const LABEL: &str = a206_core::words::NOT_SECURED;
/// Why, in one line.
pub(crate) const REASON: &str = "From the main profile: its key and its calls stay with the main vault, outside this environment.";

/// `name`, with the label when `provider` is the main profile's, for places
/// that show only text, such as a select's options.
pub(crate) fn named(provider: &ProviderConfig, name: String) -> String {
    if provider.shared {
        format!("{name} · {LABEL}")
    } else {
        name
    }
}

/// The mark: icon and label, with the reason as its title.
#[component]
pub(crate) fn NotSecured() -> Element {
    rsx! { Badge { tone: BadgeTone::Warning, title: REASON,
        Icon { name: ICON, size: IconSize::Sm } "{LABEL}"
    } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_shared_providers_are_named_not_secured() {
        let mut provider = ProviderConfig {
            id: uuid::Uuid::new_v4(),
            label: "Main".into(),
            base_url: "https://api.example.com/v1".into(),
            credential: None,
            api: Default::default(),
            shared: false,
        };
        assert_eq!(named(&provider, "Main".into()), "Main");
        provider.shared = true;
        assert_eq!(named(&provider, "Main".into()), "Main · Not secured");
    }
}
