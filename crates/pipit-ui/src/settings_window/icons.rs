//! Preferences-only symbols embedded in the executable, retaining each existing icon slot.
use gpui_kit::component::Icon;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(super) enum SettingsIcon {
    General,
    Appearance,
    Terminal,
    Interaction,
    Highlighting,
    Network,
    Monitoring,
    Vault,
    Cloud,
    History,
    Sync,
    Ai,
    Mcp,
    Keyboard,
    Search,
    Check,
    Info,
    Close,
    Refresh,
    Delete,
    ExternalLink,
}

impl SettingsIcon {
    fn svg(self) -> &'static [u8] {
        match self {
            Self::General => include_bytes!("../../assets/settings/general.svg"),
            Self::Appearance => include_bytes!("../../assets/settings/look.svg"),
            Self::Terminal => include_bytes!("../../assets/settings/term.svg"),
            Self::Interaction => include_bytes!("../../assets/settings/mouse.svg"),
            Self::Highlighting => include_bytes!("../../assets/settings/pen.svg"),
            Self::Network => include_bytes!("../../assets/settings/net.svg"),
            Self::Monitoring => include_bytes!("../../assets/settings/pulse.svg"),
            Self::Vault => include_bytes!("../../assets/settings/shield.svg"),
            Self::Cloud => include_bytes!("../../assets/settings/cloud.svg"),
            Self::History => include_bytes!("../../assets/settings/history.svg"),
            Self::Sync => include_bytes!("../../assets/settings/sync.svg"),
            Self::Ai => include_bytes!("../../assets/settings/ai.svg"),
            Self::Mcp => include_bytes!("../../assets/settings/plug.svg"),
            Self::Keyboard => include_bytes!("../../assets/settings/keys.svg"),
            Self::Search => include_bytes!("../../assets/settings/search.svg"),
            Self::Check => include_bytes!("../../assets/settings/check.svg"),
            Self::Info => include_bytes!("../../assets/settings/info.svg"),
            Self::Close => include_bytes!("../../assets/settings/close.svg"),
            Self::Refresh => include_bytes!("../../assets/settings/refresh.svg"),
            Self::Delete => include_bytes!("../../assets/settings/delete.svg"),
            Self::ExternalLink => include_bytes!("../../assets/settings/external-link.svg"),
        }
    }

    pub(super) fn icon(self) -> Icon {
        Icon::default().data(self.svg())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_window::SettingsSection;

    #[test]
    fn categories_keep_their_semantic_symbols() {
        assert_eq!(
            SettingsSection::ALL.map(SettingsSection::symbol),
            [
                SettingsIcon::General,
                SettingsIcon::Appearance,
                SettingsIcon::Terminal,
                SettingsIcon::Highlighting,
                SettingsIcon::Interaction,
                SettingsIcon::Network,
                #[cfg(target_os = "windows")]
                SettingsIcon::ExternalLink,
                SettingsIcon::Vault,
                SettingsIcon::Cloud,
                SettingsIcon::History,
                SettingsIcon::Ai,
                SettingsIcon::Mcp,
                SettingsIcon::Keyboard,
            ],
        );
    }

    #[test]
    fn category_and_existing_control_resources_share_the_same_stroke_contract() {
        for icon in [
            SettingsIcon::General,
            SettingsIcon::Appearance,
            SettingsIcon::Terminal,
            SettingsIcon::Interaction,
            SettingsIcon::Highlighting,
            SettingsIcon::Network,
            SettingsIcon::Monitoring,
            SettingsIcon::Vault,
            SettingsIcon::Cloud,
            SettingsIcon::History,
            SettingsIcon::Sync,
            SettingsIcon::Ai,
            SettingsIcon::Mcp,
            SettingsIcon::Keyboard,
            SettingsIcon::Search,
            SettingsIcon::Check,
            SettingsIcon::Info,
            SettingsIcon::Close,
            SettingsIcon::Refresh,
            SettingsIcon::Delete,
            SettingsIcon::ExternalLink,
        ] {
            let svg = std::str::from_utf8(icon.svg()).unwrap();
            assert!(svg.contains("viewBox=\"0 0 24 24\""), "{icon:?}");
            assert!(svg.contains("stroke-width=\"1.7\""), "{icon:?}");
            assert!(svg.contains("stroke-linecap=\"round\""), "{icon:?}");
            assert!(svg.contains("stroke-linejoin=\"round\""), "{icon:?}");
            assert!(svg.contains("<path d=\"M"), "{icon:?}");
        }
    }
}
