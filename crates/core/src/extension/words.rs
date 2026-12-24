//! What the clients say about extensions and skills: what one may do, where
//! it may connect, and how it stands.
use super::Tone as PanelTone;
use crate::words::{Tone, plural};
use crate::{PluginSummary, SkillSummary};

/// A panel names its own colors; the clients draw them as they draw theirs.
impl From<PanelTone> for Tone {
    fn from(tone: PanelTone) -> Self {
        match tone {
            PanelTone::Neutral => Self::Neutral,
            PanelTone::Accent => Self::Accent,
            PanelTone::Success => Self::Success,
            PanelTone::Warning => Self::Warning,
            PanelTone::Danger => Self::Danger,
        }
    }
}

/// How many of the permissions it asks for `plugin` has.
pub fn permissions(plugin: &PluginSummary) -> String {
    let asked = plugin.capabilities.len();
    if asked == 0 {
        return "No permissions needed".to_owned();
    }
    let granted = plugin.capabilities.intersection(&plugin.granted).count();
    format!(
        "{granted} of {} granted",
        plural(asked, "permission", "permissions")
    )
}

/// Whether `plugin` is on but lacks a permission it asks for, so some of
/// what it offers does not work.
pub fn lacks_permissions(plugin: &PluginSummary) -> bool {
    plugin.enabled && !plugin.capabilities.is_subset(&plugin.granted)
}

/// Where an extension's network permission may connect; nothing when it
/// names no host.
pub fn network_destinations(hosts: &[String]) -> Option<String> {
    if hosts.is_empty() {
        None
    } else if hosts.iter().any(|host| host == "*") {
        Some(
            "Network: any public HTTPS site; private and local addresses are always refused."
                .to_owned(),
        )
    } else {
        Some(format!("Network: only {}", hosts.join(", ")))
    }
}

/// The first characters of a package digest, enough to tell packages apart.
pub fn short_digest(digest: &str) -> &str {
    digest.get(..12).unwrap_or(digest)
}

/// Whether a skill is offered to agents, and why not.
pub fn skill_state(skill: &SkillSummary) -> (Tone, &'static str) {
    if skill.failure.is_some() {
        (Tone::Danger, "Cannot be read")
    } else if skill.enabled {
        (Tone::Success, "Enabled")
    } else if skill.changed {
        (Tone::Warning, "Changed since approval")
    } else {
        (Tone::Neutral, "Off")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capability, ErrorKind, ErrorReport, PluginSource};
    use std::collections::BTreeSet;
    use uuid::Uuid;

    fn plugin(asks: &[Capability], granted: &[Capability]) -> PluginSummary {
        PluginSummary {
            id: Uuid::new_v4().to_string(),
            name: Uuid::new_v4().to_string(),
            description: String::new(),
            capabilities: asks.iter().copied().collect(),
            enabled: true,
            version: String::new(),
            granted: granted.iter().copied().collect(),
            tools: vec![],
            panels: vec![],
            triggers: vec![],
            hooks: vec![],
            hosts: vec![],
            source: PluginSource::Bundled,
        }
    }

    #[test]
    fn an_extension_says_how_much_of_what_it_asks_for_it_has() {
        let asks = [Capability::ReadWorkspace, Capability::Network];
        let some = plugin(&asks, &asks[..1]);
        assert_eq!(permissions(&some), "1 of 2 permissions granted");
        assert!(lacks_permissions(&some));
        let all = plugin(&asks, &asks);
        assert_eq!(permissions(&all), "2 of 2 permissions granted");
        assert!(!lacks_permissions(&all));
        let off = PluginSummary {
            enabled: false,
            ..some
        };
        assert!(!lacks_permissions(&off), "it does nothing while it is off");
        let one = plugin(&asks[..1], &[]);
        assert_eq!(permissions(&one), "0 of 1 permission granted");
        assert_eq!(permissions(&plugin(&[], &[])), "No permissions needed");
    }

    #[test]
    fn destinations_name_the_hosts_or_any_public_site() {
        assert_eq!(network_destinations(&[]), None);
        let host = format!("{}.example", Uuid::new_v4().simple());
        let hosts = [host.clone(), "b.example".to_owned()];
        assert_eq!(
            network_destinations(&hosts),
            Some(format!("Network: only {host}, b.example"))
        );
        let any = network_destinations(&[host, "*".to_owned()]).unwrap();
        assert!(any.contains("any public HTTPS site"), "{any}");
    }

    #[test]
    fn a_digest_is_cut_short_unless_it_is_short() {
        let digest = Uuid::new_v4().simple().to_string();
        assert_eq!(short_digest(&digest), &digest[..12]);
        assert_eq!(short_digest("abc"), "abc");
    }

    #[test]
    fn a_skill_says_why_it_is_not_offered() {
        let off = SkillSummary::default();
        assert_eq!(skill_state(&off), (Tone::Neutral, "Off"));
        let changed = SkillSummary {
            changed: true,
            ..off.clone()
        };
        assert_eq!(skill_state(&changed).0, Tone::Warning);
        let enabled = SkillSummary {
            enabled: true,
            ..off.clone()
        };
        assert_eq!(skill_state(&enabled), (Tone::Success, "Enabled"));
        let broken = SkillSummary {
            failure: Some(ErrorReport::new(ErrorKind::Other, "unreadable")),
            ..changed
        };
        assert_eq!(skill_state(&broken).0, Tone::Danger);
    }

    #[test]
    fn a_panels_colors_are_the_clients_own() {
        let tones: BTreeSet<String> = [
            PanelTone::Neutral,
            PanelTone::Accent,
            PanelTone::Success,
            PanelTone::Warning,
            PanelTone::Danger,
        ]
        .map(|tone| {
            let shown = Tone::from(tone);
            assert_eq!(format!("{shown:?}"), format!("{tone:?}"));
            format!("{shown:?}")
        })
        .into();
        assert_eq!(tones.len(), 5);
    }
}
